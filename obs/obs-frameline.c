#define _GNU_SOURCE

#include <obs/obs-module.h>
#include <obs/graphics/graphics.h>

#include <sys/eventfd.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <pthread.h>
#include <poll.h>

#include <errno.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define FRAMELINE_DMABUF_MAGIC 0x46524D31u
#define FRAMELINE_DMABUF_VERSION 1u
#define FRAMELINE_SOCKET_FILENAME "frameline-dmabuf.sock"
#define FRAMELINE_DEFAULT_WIDTH 1920u
#define FRAMELINE_DEFAULT_HEIGHT 1080u
#define FLAG_SLATE 1u
#define KEEP_ACTIVE "keep_active_when_hidden"
#define FRAMELINE_RECONNECT_MS 500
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
	obs_source_t *obs_source;
	pthread_t thread;
	pthread_mutex_t mutex;
	atomic_bool stop;
	atomic_uint width;
	atomic_uint height;
	atomic_bool clear_texture;
	atomic_uint demand;
	int wake_fd;
	int pending_fd;
	struct frameline_dmabuf_msg pending_msg;
	gs_texture_t *texture;
};

enum demand_flag {
	DEMAND_SHOWING = 1,
	DEMAND_ALWAYS = 2,
};

static bool wire_message_valid(const struct frameline_dmabuf_msg *msg, int fd)
{
	if (msg->magic != FRAMELINE_DMABUF_MAGIC || msg->version != FRAMELINE_DMABUF_VERSION ||
	    (msg->flags & ~FLAG_SLATE) != 0 || msg->offset != 0 || msg->modifier != 0)
		return false;

	if (fd < 0)
		return msg->flags == FLAG_SLATE && msg->width == 0 && msg->height == 0 && msg->stride == 0 &&
		       (msg->drm_format == 0 || msg->drm_format == FRAMELINE_DRM_FORMAT_XRGB8888);

	return msg->drm_format == FRAMELINE_DRM_FORMAT_XRGB8888 && msg->width >= 1 && msg->width <= 7680 &&
	       msg->height >= 1 && msg->height <= 4320 && msg->stride == msg->width * 4u;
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

	int fd = socket(AF_UNIX, SOCK_SEQPACKET | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
	if (fd < 0)
		return -1;

	/* Linux AF_UNIX returns EAGAIN for a full backlog. Retry with a fresh socket. */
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
	if (fd < 0)
		atomic_store(&source->clear_texture, true);
	else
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

/* One packet per poll so even a continuously readable socket cannot starve shutdown. */
static bool receive_frame(struct frameline_source *source, int socket_fd)
{
	struct frameline_dmabuf_msg msg;
	union {
		char bytes[CMSG_SPACE(sizeof(int) * FRAMELINE_MAX_RECV_FDS)];
		struct cmsghdr align;
	} control;
	struct iovec iov = {.iov_base = &msg, .iov_len = sizeof(msg)};
	struct msghdr message = {
		.msg_iov = &iov,
		.msg_iovlen = 1,
		.msg_control = control.bytes,
		.msg_controllen = sizeof(control.bytes),
	};

	ssize_t received = recvmsg(socket_fd, &message, MSG_CMSG_CLOEXEC | MSG_DONTWAIT);
	if (received < 0) {
		if (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK)
			return true;
		blog(LOG_WARNING, "frameline: DMA-BUF socket receive failed: %s", strerror(errno));
		return false;
	}

	int fds[FRAMELINE_MAX_RECV_FDS];
	size_t count = extract_received_fds(&message, fds);
	int fd = count ? fds[0] : -1;
	if (received != (ssize_t)sizeof(msg) || (message.msg_flags & (MSG_TRUNC | MSG_CTRUNC)) ||
	    count > 1 || !wire_message_valid(&msg, fd)) {
		close_received_fds(fds, count);
		if (received != 0)
			blog(LOG_WARNING, "frameline: invalid DMA-BUF packet (%zd bytes, %zu FDs)", received, count);
		return false;
	}

	publish_frame(source, &msg, fd);
	return true;
}

static void wake_receiver(struct frameline_source *source)
{
	/* EAGAIN means a wakeup is already pending. */
	while (eventfd_write(source->wake_fd, 1) < 0 && errno == EINTR)
		;
}

static void *frameline_socket_thread(void *data)
{
	struct frameline_source *source = data;
	struct pollfd events[] = {
		{.fd = source->wake_fd, .events = POLLIN},
		{.fd = -1, .events = POLLIN},
	};
	bool connect_error_reported = false;
	bool retry = false;

	while (!atomic_load(&source->stop)) {
		if (!retry && events[1].fd < 0 && atomic_load(&source->demand)) {
			events[1].fd = connect_dmabuf_socket();
			if (events[1].fd < 0 && !connect_error_reported) {
				blog(LOG_WARNING, "frameline: unable to connect to DMA-BUF socket: %s", strerror(errno));
				connect_error_reported = true;
			}
			if (events[1].fd >= 0)
				connect_error_reported = false;
			retry = events[1].fd < 0;
		}

		int result = poll(events, 2, retry ? FRAMELINE_RECONNECT_MS : -1);
		if (result < 0) {
			if (errno == EINTR)
				continue;
			blog(LOG_WARNING, "frameline: DMA-BUF poll failed: %s", strerror(errno));
			break;
		}
		if (result == 0) {
			retry = false;
			continue;
		}
		if (events[0].revents) {
			eventfd_t value;
			if (eventfd_read(source->wake_fd, &value) < 0 && errno == EINTR)
				continue;
			retry = false;
			if (atomic_load(&source->demand) && !atomic_load(&source->stop))
				continue;
		} else if (!(events[1].revents & (POLLERR | POLLHUP | POLLNVAL)) &&
		           receive_frame(source, events[1].fd)) {
			continue;
		} else {
			/* Back off after EOF or a bad packet, but allow immediate cancellation. */
			retry = true;
		}

		close_fd_if_open(events[1].fd);
		events[1].fd = -1;
		publish_frame(source, NULL, -1);
	}
	close_fd_if_open(events[1].fd);
	publish_frame(source, NULL, -1);
	return NULL;
}

/* Texture operations belong exclusively to the graphics thread. */
static void import_pending_frame(struct frameline_source *source)
{
	pthread_mutex_lock(&source->mutex);
	int fd = source->pending_fd;
	struct frameline_dmabuf_msg msg = source->pending_msg;
	source->pending_fd = -1;
	bool clear = atomic_exchange(&source->clear_texture, false);
	pthread_mutex_unlock(&source->mutex);

	if (!clear && fd < 0)
		return;

	if (source->texture) {
		gs_texture_destroy(source->texture);
		source->texture = NULL;
	}
	if (fd < 0)
		return;

	source->texture = gs_texture_create_from_dmabuf(msg.width, msg.height, msg.drm_format, GS_BGRX, 1, &fd,
	                                                  &msg.stride, &msg.offset, &msg.modifier);
	close_fd_if_open(fd);
	if (!source->texture) {
		atomic_store(&source->clear_texture, true);
		blog(LOG_WARNING, "frameline: failed to import DMA-BUF texture (%ux%u)", msg.width, msg.height);
		return;
	}
	if (!(msg.flags & FLAG_SLATE)) {
		atomic_store(&source->width, msg.width);
		atomic_store(&source->height, msg.height);
	}
}

static void set_demand(struct frameline_source *source, unsigned int flag, bool enabled)
{
	unsigned int prev = enabled ? atomic_fetch_or(&source->demand, flag)
	                            : atomic_fetch_and(&source->demand, ~flag);
	if (!enabled && prev == flag)
		publish_frame(source, NULL, -1);
	if ((enabled && prev == 0) || (!enabled && prev == flag))
		wake_receiver(source);
}

/* Program activation can change while a source is hidden or visible in preview. */
static void frameline_sync_visibility(void *data)
{
	struct frameline_source *source = data;
	set_demand(source, DEMAND_SHOWING, obs_source_showing(source->obs_source));
}

static void frameline_show(void *data)
{
	set_demand(data, DEMAND_SHOWING, true);
}

static void frameline_hide(void *data)
{
	set_demand(data, DEMAND_SHOWING, false);
}

static void frameline_update(void *data, obs_data_t *settings)
{
	set_demand(data, DEMAND_ALWAYS, obs_data_get_bool(settings, KEEP_ACTIVE));
}

static obs_properties_t *frameline_properties(void *data)
{
	(void)data;
	obs_properties_t *props = obs_properties_create();
	obs_properties_add_bool(props, KEEP_ACTIVE, "Keep camera active when hidden");
	return props;
}

static void frameline_defaults(obs_data_t *settings)
{
	obs_data_set_default_bool(settings, KEEP_ACTIVE, false);
}

static const char *frameline_get_name(void *type_data)
{
	(void)type_data;
	return "GoPro HERO13 Black (frameline zero-copy)";
}

static void *frameline_create(obs_data_t *settings, obs_source_t *source)
{
	struct frameline_source *context = calloc(1, sizeof(*context));
	if (context == NULL)
		return NULL;

	context->obs_source = source;
	context->pending_fd = -1;
	atomic_init(&context->stop, false);
	atomic_init(&context->clear_texture, false);
	atomic_init(&context->demand, obs_data_get_bool(settings, KEEP_ACTIVE) ? DEMAND_ALWAYS : 0);
	atomic_init(&context->width, FRAMELINE_DEFAULT_WIDTH);
	atomic_init(&context->height, FRAMELINE_DEFAULT_HEIGHT);

	if (pthread_mutex_init(&context->mutex, NULL) != 0) {
		free(context);
		return NULL;
	}

	context->wake_fd = eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK);
	if (context->wake_fd < 0) {
		pthread_mutex_destroy(&context->mutex);
		free(context);
		return NULL;
	}

	int thread_result = pthread_create(&context->thread, NULL, frameline_socket_thread, context);
	if (thread_result != 0) {
		blog(LOG_ERROR, "frameline: failed to start DMA-BUF receiver thread: %s", strerror(thread_result));
		close_fd_if_open(context->wake_fd);
		pthread_mutex_destroy(&context->mutex);
		free(context);
		return NULL;
	}
	return context;
}

static void frameline_destroy(void *data)
{
	struct frameline_source *context = data;
	if (context == NULL)
		return;

	atomic_store(&context->stop, true);
	wake_receiver(context);
	(void)pthread_join(context->thread, NULL);
	close_fd_if_open(context->wake_fd);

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
	struct frameline_source *context = data;
	import_pending_frame(context);
	uint32_t width = frameline_get_width(context);
	uint32_t height = frameline_get_height(context);
	if (context->texture && !atomic_load(&context->clear_texture)) {
		effect = obs_get_base_effect(OBS_EFFECT_DEFAULT);
		gs_effect_set_texture(gs_effect_get_param_by_name(effect, "image"), context->texture);
		while (gs_effect_loop(effect, "Draw"))
			gs_draw_sprite(context->texture, 0, width, height);
	} else {
		effect = obs_get_base_effect(OBS_EFFECT_SOLID);
		gs_effect_set_color(gs_effect_get_param_by_name(effect, "color"), 0xff000000);
		while (gs_effect_loop(effect, "Solid"))
			gs_draw_sprite(NULL, 0, width, height);
	}
}

static struct obs_source_info frameline_source_info = {
	.id = "frameline_dmabuf_source",
	.type = OBS_SOURCE_TYPE_INPUT,
	.output_flags = OBS_SOURCE_VIDEO | OBS_SOURCE_CUSTOM_DRAW,
	.get_name = frameline_get_name,
	.create = frameline_create,
	.destroy = frameline_destroy,
	.get_properties = frameline_properties,
	.get_defaults = frameline_defaults,
	.update = frameline_update,
	.activate = frameline_sync_visibility,
	.deactivate = frameline_sync_visibility,
	.show = frameline_show,
	.hide = frameline_hide,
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
