#define _GNU_SOURCE

#include <obs/obs-module.h>
#include <obs/graphics/graphics.h>

#include <sys/socket.h>
#include <sys/un.h>
#include <pthread.h>
#include <poll.h>

#include <errno.h>
#include <fcntl.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define FRAMELINE_DMABUF_MAGIC 0x46524D31u
#define FRAMELINE_DMABUF_VERSION 1u
#define FRAMELINE_SOCKET_FILENAME "frameline-dmabuf.sock"
#define FRAMELINE_DEFAULT_WIDTH 1920u
#define FRAMELINE_DEFAULT_HEIGHT 1080u
#define FRAMELINE_MAX_DIMENSION 16384u
#define FRAMELINE_RECONNECT_MS 500
#define FRAMELINE_POLL_MS 250
#define FRAMELINE_MAX_RECV_FDS 8

#define FRAMELINE_DRM_FORMAT_XRGB8888                                                                        \
	((uint32_t)'X' | ((uint32_t)'R' << 8) | ((uint32_t)'2' << 16) | ((uint32_t)'4' << 24))

struct frameline_dmabuf_msg {
	uint32_t magic;
	uint32_t version;
	uint32_t width;
	uint32_t height;
	uint32_t drm_format;
	uint32_t stride;
	uint32_t offset;
	uint32_t flags;
	uint64_t modifier;
	uint64_t seq;
};

_Static_assert(sizeof(struct frameline_dmabuf_msg) == 48, "frameline DMA-BUF wire message must remain 48 bytes");
_Static_assert(offsetof(struct frameline_dmabuf_msg, modifier) == 32, "unexpected DMA-BUF wire message layout");
_Static_assert(offsetof(struct frameline_dmabuf_msg, seq) == 40, "unexpected DMA-BUF wire message layout");
_Static_assert(FRAMELINE_DRM_FORMAT_XRGB8888 == 0x34325258u, "unexpected XRGB8888 fourcc");

struct frameline_source {
	pthread_t thread;
	pthread_mutex_t mutex;
	atomic_bool stop;
	atomic_uint width;
	atomic_uint height;
	bool thread_started;
	int pending_fd;
	struct frameline_dmabuf_msg pending_msg;
	gs_texture_t *texture;
};

struct frameline_rx_state {
	uint8_t bytes[sizeof(struct frameline_dmabuf_msg)];
	size_t len;
};

static bool wire_message_valid(const struct frameline_dmabuf_msg *msg)
{
	if (msg->magic != FRAMELINE_DMABUF_MAGIC || msg->version != FRAMELINE_DMABUF_VERSION)
		return false;
	if (msg->width == 0 || msg->width > FRAMELINE_MAX_DIMENSION || msg->height == 0 ||
	    msg->height > FRAMELINE_MAX_DIMENSION)
		return false;
	if (msg->drm_format != FRAMELINE_DRM_FORMAT_XRGB8888)
		return false;
	return (uint64_t)msg->stride >= (uint64_t)msg->width * 4u;
}

static void close_fd_if_open(int fd)
{
	if (fd >= 0)
		(void)close(fd);
}

static int connect_dmabuf_socket(void)
{
	const char *runtime_dir = getenv("XDG_RUNTIME_DIR");
	if (runtime_dir == NULL || runtime_dir[0] == '\0') {
		errno = ENOENT;
		return -1;
	}

	struct sockaddr_un addr;
	memset(&addr, 0, sizeof(addr));
	addr.sun_family = AF_UNIX;
	int len = snprintf(addr.sun_path, sizeof(addr.sun_path), "%s/%s", runtime_dir, FRAMELINE_SOCKET_FILENAME);
	if (len < 0 || (size_t)len >= sizeof(addr.sun_path)) {
		errno = ENAMETOOLONG;
		return -1;
	}

	int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (fd < 0)
		return -1;

	if (connect(fd, (struct sockaddr *)&addr, sizeof(addr)) < 0) {
		int saved_errno = errno;
		close_fd_if_open(fd);
		errno = saved_errno;
		return -1;
	}
	return fd;
}

static void publish_frame(struct frameline_source *source, const struct frameline_dmabuf_msg *msg, int fd)
{
	pthread_mutex_lock(&source->mutex);
	close_fd_if_open(source->pending_fd);
	source->pending_fd = fd;
	source->pending_msg = *msg;
	pthread_mutex_unlock(&source->mutex);
}

static size_t extract_received_fds(struct msghdr *message, int fds[FRAMELINE_MAX_RECV_FDS])
{
	size_t fd_count = 0;
	for (struct cmsghdr *cmsg = CMSG_FIRSTHDR(message); cmsg != NULL;
	     cmsg = CMSG_NXTHDR(message, cmsg)) {
		if (cmsg->cmsg_level != SOL_SOCKET || cmsg->cmsg_type != SCM_RIGHTS ||
		    cmsg->cmsg_len < CMSG_LEN(0))
			continue;

		size_t payload_len = cmsg->cmsg_len - CMSG_LEN(0);
		size_t cmsg_fd_count = payload_len / sizeof(int);
		for (size_t i = 0; i < cmsg_fd_count; i++) {
			int received_fd;
			memcpy(&received_fd, CMSG_DATA(cmsg) + i * sizeof(received_fd), sizeof(received_fd));
			if (fd_count < FRAMELINE_MAX_RECV_FDS) {
				fds[fd_count++] = received_fd;
			} else {
				close_fd_if_open(received_fd);
			}
		}
	}
	return fd_count;
}

static void close_received_fds(int fds[FRAMELINE_MAX_RECV_FDS], size_t fd_count)
{
	for (size_t i = 0; i < fd_count; i++)
		close_fd_if_open(fds[i]);
}

static bool complete_frame(struct frameline_source *source, struct frameline_rx_state *rx, int fd)
{
	struct frameline_dmabuf_msg msg;
	memcpy(&msg, rx->bytes, sizeof(msg));
	rx->len = 0;

	if (!wire_message_valid(&msg)) {
		blog(LOG_WARNING,
		     "frameline: rejecting invalid DMA-BUF wire message (magic=0x%08x version=%u width=%u height=%u)",
		     (unsigned int)msg.magic, (unsigned int)msg.version, (unsigned int)msg.width,
		     (unsigned int)msg.height);
		close_fd_if_open(fd);
		return true;
	}

	publish_frame(source, &msg, fd);
	return true;
}

/* Returns 1 to remain connected, 0 for orderly EOF, and -1 for a socket/protocol error. */
static int receive_frames(struct frameline_source *source, int socket_fd, struct frameline_rx_state *rx)
{
	for (;;) {
		if (rx->len == sizeof(rx->bytes)) {
			blog(LOG_WARNING, "frameline: DMA-BUF stream reached a message boundary without an FD");
			rx->len = 0;
			return -1;
		}

		union {
			char bytes[CMSG_SPACE(sizeof(int) * FRAMELINE_MAX_RECV_FDS)];
			struct cmsghdr align;
		} control;
		struct iovec iov = {
			.iov_base = rx->bytes + rx->len,
			.iov_len = sizeof(rx->bytes) - rx->len,
		};
		struct msghdr message;
		memset(&message, 0, sizeof(message));
		message.msg_iov = &iov;
		message.msg_iovlen = 1;
		message.msg_control = control.bytes;
		message.msg_controllen = sizeof(control.bytes);

		ssize_t received = recvmsg(socket_fd, &message, MSG_CMSG_CLOEXEC | MSG_DONTWAIT);
		if (received < 0) {
			if (errno == EINTR)
				continue;
			if (errno == EAGAIN || errno == EWOULDBLOCK)
				return 1;
			blog(LOG_WARNING, "frameline: DMA-BUF socket receive failed: %s", strerror(errno));
			return -1;
		}

		int fds[FRAMELINE_MAX_RECV_FDS] = {-1};
		size_t fd_count = extract_received_fds(&message, fds);
		if ((message.msg_flags & MSG_CTRUNC) != 0) {
			blog(LOG_WARNING, "frameline: DMA-BUF ancillary data was truncated");
			close_received_fds(fds, fd_count);
			return -1;
		}

		if (received == 0) {
			close_received_fds(fds, fd_count);
			if (rx->len != 0) {
				blog(LOG_WARNING, "frameline: DMA-BUF stream closed with %zu partial message bytes", rx->len);
				rx->len = 0;
			}
			return 0;
		}

		rx->len += (size_t)received;
		if ((message.msg_flags & MSG_TRUNC) != 0) {
			blog(LOG_WARNING, "frameline: DMA-BUF stream datagram truncation flag was unexpectedly set");
			close_received_fds(fds, fd_count);
			rx->len = 0;
			return -1;
		}

		if (fd_count > 1) {
			blog(LOG_WARNING, "frameline: closing %zu unexpected extra DMA-BUF FDs", fd_count - 1);
			for (size_t i = 1; i < fd_count; i++)
				close_fd_if_open(fds[i]);
		}

		if (fd_count > 0) {
			int frame_fd = fds[0];
			if (rx->len != sizeof(rx->bytes) || frame_fd < 0) {
				blog(LOG_WARNING,
				     "frameline: DMA-BUF FD arrived at invalid stream position (%zu of %zu bytes)",
				     rx->len, sizeof(rx->bytes));
				close_fd_if_open(frame_fd);
				rx->len = 0;
				return -1;
			}
			if (!complete_frame(source, rx, frame_fd))
				return -1;
			continue;
		}

		if (rx->len == sizeof(rx->bytes)) {
			blog(LOG_WARNING, "frameline: complete DMA-BUF message arrived without its SCM_RIGHTS FD");
			rx->len = 0;
			return -1;
		}
	}
}

static void interruptible_sleep(struct frameline_source *source, unsigned int milliseconds)
{
	while (milliseconds > 0 && !atomic_load_explicit(&source->stop, memory_order_relaxed)) {
		unsigned int step = milliseconds < 100u ? milliseconds : 100u;
		struct timespec ts = {
			.tv_sec = (time_t)(step / 1000u),
			.tv_nsec = (long)(step % 1000u) * 1000000L,
		};
		(void)nanosleep(&ts, NULL);
		milliseconds -= step;
	}
}

static void *frameline_socket_thread(void *data)
{
	struct frameline_source *source = data;
	bool connect_error_reported = false;

	while (!atomic_load_explicit(&source->stop, memory_order_relaxed)) {
		int socket_fd = connect_dmabuf_socket();
		if (socket_fd < 0) {
			if (!connect_error_reported) {
				blog(LOG_WARNING, "frameline: unable to connect to DMA-BUF socket: %s", strerror(errno));
				connect_error_reported = true;
			}
			interruptible_sleep(source, FRAMELINE_RECONNECT_MS);
			continue;
		}

		if (connect_error_reported)
			blog(LOG_INFO, "frameline: connected to DMA-BUF socket");
		connect_error_reported = false;

		struct frameline_rx_state rx = {
			.len = 0,
		};
		bool reconnect = false;
		while (!reconnect && !atomic_load_explicit(&source->stop, memory_order_relaxed)) {
			struct pollfd pfd = {
				.fd = socket_fd,
				.events = POLLIN,
				.revents = 0,
			};

			int poll_result;
			do {
				poll_result = poll(&pfd, 1, FRAMELINE_POLL_MS);
			} while (poll_result < 0 && errno == EINTR &&
			         !atomic_load_explicit(&source->stop, memory_order_relaxed));

			if (poll_result < 0) {
				blog(LOG_WARNING, "frameline: DMA-BUF socket poll failed: %s", strerror(errno));
				reconnect = true;
				continue;
			}
			if (poll_result == 0)
				continue;
			if ((pfd.revents & POLLIN) != 0) {
				int receive_result = receive_frames(source, socket_fd, &rx);
				if (receive_result <= 0) {
					reconnect = true;
					continue;
				}
			}
			if ((pfd.revents & (POLLERR | POLLHUP | POLLNVAL)) != 0)
				reconnect = true;
		}

		close_fd_if_open(socket_fd);
		if (!atomic_load_explicit(&source->stop, memory_order_relaxed))
			interruptible_sleep(source, FRAMELINE_RECONNECT_MS);
	}
	return NULL;
}

static void import_pending_frame(struct frameline_source *source)
{
	pthread_mutex_lock(&source->mutex);
	int fd = source->pending_fd;
	struct frameline_dmabuf_msg msg = source->pending_msg;
	source->pending_fd = -1;
	pthread_mutex_unlock(&source->mutex);

	if (fd < 0)
		return;

	gs_texture_t *texture = NULL;
	if (wire_message_valid(&msg)) {
		const uint32_t stride = msg.stride;
		const uint32_t offset = msg.offset;
		const uint64_t modifier = msg.modifier;
		texture = gs_texture_create_from_dmabuf(msg.width, msg.height, msg.drm_format, GS_BGRX, 1, &fd,
		                                        &stride, &offset, &modifier);
	}
	close_fd_if_open(fd);

	if (texture != NULL) {
		if (source->texture != NULL)
			gs_texture_destroy(source->texture);
		source->texture = texture;
		atomic_store_explicit(&source->width, msg.width, memory_order_relaxed);
		atomic_store_explicit(&source->height, msg.height, memory_order_relaxed);
	}
}

static const char *frameline_get_name(void *type_data)
{
	(void)type_data;
	return "GoPro HERO13 Black (frameline zero-copy)";
}

static void *frameline_create(obs_data_t *settings, obs_source_t *source)
{
	(void)settings;
	struct frameline_source *context = calloc(1, sizeof(*context));
	if (context == NULL)
		return NULL;

	(void)source;
	context->pending_fd = -1;
	atomic_init(&context->stop, false);
	atomic_init(&context->width, FRAMELINE_DEFAULT_WIDTH);
	atomic_init(&context->height, FRAMELINE_DEFAULT_HEIGHT);

	if (pthread_mutex_init(&context->mutex, NULL) != 0) {
		free(context);
		return NULL;
	}

	int thread_result = pthread_create(&context->thread, NULL, frameline_socket_thread, context);
	if (thread_result != 0) {
		blog(LOG_ERROR, "frameline: failed to start DMA-BUF receiver thread: %s", strerror(thread_result));
		pthread_mutex_destroy(&context->mutex);
		free(context);
		return NULL;
	}
	context->thread_started = true;
	return context;
}

static void frameline_destroy(void *data)
{
	struct frameline_source *context = data;
	if (context == NULL)
		return;

	atomic_store_explicit(&context->stop, true, memory_order_relaxed);
	if (context->thread_started)
		(void)pthread_join(context->thread, NULL);

	close_fd_if_open(context->pending_fd);
	context->pending_fd = -1;

	if (context->texture != NULL) {
		obs_enter_graphics();
		gs_texture_destroy(context->texture);
		obs_leave_graphics();
		context->texture = NULL;
	}

	pthread_mutex_destroy(&context->mutex);
	free(context);
}

static uint32_t frameline_get_width(void *data)
{
	struct frameline_source *context = data;
	return (uint32_t)atomic_load_explicit(&context->width, memory_order_relaxed);
}

static uint32_t frameline_get_height(void *data)
{
	struct frameline_source *context = data;
	return (uint32_t)atomic_load_explicit(&context->height, memory_order_relaxed);
}

static void frameline_video_render(void *data, gs_effect_t *effect)
{
	(void)effect;
	struct frameline_source *context = data;
	import_pending_frame(context);

	gs_texture_t *texture = context->texture;
	if (texture != NULL)
		obs_source_draw(texture, 0, 0, 0, 0, false);
}

static struct obs_source_info frameline_source_info = {
	.id = "frameline_dmabuf_source",
	.type = OBS_SOURCE_TYPE_INPUT,
	.output_flags = OBS_SOURCE_VIDEO | OBS_SOURCE_CUSTOM_DRAW,
	.get_name = frameline_get_name,
	.create = frameline_create,
	.destroy = frameline_destroy,
	.get_width = frameline_get_width,
	.get_height = frameline_get_height,
	.video_render = frameline_video_render,
	.icon_type = OBS_ICON_TYPE_CAMERA,
};

OBS_DECLARE_MODULE()
OBS_MODULE_AUTHOR("frameline contributors")

bool obs_module_load(void)
{
	obs_register_source(&frameline_source_info);
	return true;
}
