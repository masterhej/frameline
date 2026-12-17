#define FRAMELINE_VK_COMPUTE_ONLY
#include <vulkan/vulkan.h>
#include <fcntl.h>
#include <unistd.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>

enum { SLOTS = 8, PARAM_BYTES = 72 };
#define CHECK(expr) do { if ((expr) != VK_SUCCESS) return 0; } while (0)

typedef struct {
    VkBuffer handle;
    VkDeviceMemory memory;
    void *map;
    VkDeviceSize size;
    int released;
} Buffer;

typedef struct {
    VkInstance instance;
    VkPhysicalDevice gpu;
    VkDevice device;
    VkQueue queue;
    uint32_t family;
    VkCommandPool pool;
    VkCommandBuffer cmd;
    VkDescriptorSetLayout bindings;
    VkDescriptorPool descriptors;
    VkDescriptorSet sets[SLOTS];
    VkFence fence;
    VkPipelineLayout layout;
    VkPipeline pipeline;
    VkShaderModule shader;
    PFN_vkGetMemoryFdKHR export_fd;
    Buffer input, nv12, bgrx[SLOTS];
    uint32_t width, height;
} Grade;

static const VkExternalMemoryHandleTypeFlagBits dma_buf =
    VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT;

static const char *const export_extensions[] = {
    VK_KHR_EXTERNAL_MEMORY_FD_EXTENSION_NAME,
    VK_EXT_EXTERNAL_MEMORY_DMA_BUF_EXTENSION_NAME,
};

static int supports_export(VkPhysicalDevice gpu)
{
    uint32_t count = 0;
    CHECK(vkEnumerateDeviceExtensionProperties(gpu, NULL, &count, NULL));
    if (!count)
        return 0;
    VkExtensionProperties *extensions = calloc(count, sizeof(*extensions));
    if (!extensions)
        return 0;
    int drm = 0, fd = 0, dma = 0;
    if (vkEnumerateDeviceExtensionProperties(gpu, NULL, &count, extensions) == VK_SUCCESS) {
        for (uint32_t i = 0; i < count; ++i) {
            const char *name = extensions[i].extensionName;
            drm |= !strcmp(name, VK_EXT_PHYSICAL_DEVICE_DRM_EXTENSION_NAME);
            fd |= !strcmp(name, export_extensions[0]);
            dma |= !strcmp(name, export_extensions[1]);
        }
    }
    free(extensions);
    return drm && fd && dma;
}

// Match the exact DRM device opened for VA, including on multi-card systems
// with identical PCI IDs. A negative fd requests host readback for parity tests.
static int matches(VkPhysicalDevice gpu, int fd)
{
    VkPhysicalDeviceProperties basic;
    vkGetPhysicalDeviceProperties(gpu, &basic);
    if (basic.apiVersion < VK_API_VERSION_1_2)
        return 0;
    if (fd >= 0 && !supports_export(gpu))
        return 0;
    VkPhysicalDeviceDrmPropertiesEXT drm = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRM_PROPERTIES_EXT,
    };
    VkPhysicalDeviceProperties2 props = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
        .pNext = fd < 0 ? NULL : &drm,
    };
    vkGetPhysicalDeviceProperties2(gpu, &props);
    VkPhysicalDevice8BitStorageFeatures bytes = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_8BIT_STORAGE_FEATURES,
    };
    VkPhysicalDeviceFeatures2 features = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, .pNext = &bytes,
    };
    vkGetPhysicalDeviceFeatures2(gpu, &features);
    if (!bytes.storageBuffer8BitAccess)
        return 0;
    if (fd < 0)
        return 1;
    struct stat st;
    if (fstat(fd, &st) || !S_ISCHR(st.st_mode) || !drm.hasRender ||
        drm.renderMajor != major(st.st_rdev) || drm.renderMinor != minor(st.st_rdev))
        return 0;
    VkPhysicalDeviceExternalBufferInfo info = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_BUFFER_INFO,
        .usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, .handleType = dma_buf,
    };
    VkExternalBufferProperties out = { .sType = VK_STRUCTURE_TYPE_EXTERNAL_BUFFER_PROPERTIES };
    vkGetPhysicalDeviceExternalBufferProperties(gpu, &info, &out);
    return out.externalMemoryProperties.externalMemoryFeatures &
           VK_EXTERNAL_MEMORY_FEATURE_EXPORTABLE_BIT;
}

static int create_device(Grade *g, int fd)
{
    VkApplicationInfo app = {
        .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO, .pApplicationName = "frameline",
        .apiVersion = VK_API_VERSION_1_2,
    };
    VkInstanceCreateInfo instance = {
        .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &app,
    };
    CHECK(vkCreateInstance(&instance, NULL, &g->instance));
    uint32_t count = 0;
    CHECK(vkEnumeratePhysicalDevices(g->instance, &count, NULL));
    if (!count)
        return 0;
    VkPhysicalDevice *devices = calloc(count, sizeof(*devices));
    if (!devices)
        return 0;
    if (vkEnumeratePhysicalDevices(g->instance, &count, devices) == VK_SUCCESS) {
        for (uint32_t i = 0; i < count; ++i) {
            if (matches(devices[i], fd)) {
                g->gpu = devices[i];
                break;
            }
        }
    }
    free(devices);
    if (!g->gpu)
        return 0;
    vkGetPhysicalDeviceQueueFamilyProperties(g->gpu, &count, NULL);
    VkQueueFamilyProperties *families = calloc(count, sizeof(*families));
    if (!families)
        return 0;
    vkGetPhysicalDeviceQueueFamilyProperties(g->gpu, &count, families);
    while (g->family < count && !(families[g->family].queueFlags & VK_QUEUE_COMPUTE_BIT))
        ++g->family;
    free(families);
    if (g->family == count)
        return 0;
    float priority = 1.f;
    VkDeviceQueueCreateInfo queue = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, .queueFamilyIndex = g->family,
        .queueCount = 1, .pQueuePriorities = &priority,
    };
    VkPhysicalDevice8BitStorageFeatures bytes = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_8BIT_STORAGE_FEATURES,
        .storageBuffer8BitAccess = VK_TRUE,
    };
    VkDeviceCreateInfo device = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .pNext = &bytes,
        .queueCreateInfoCount = 1, .pQueueCreateInfos = &queue,
        .enabledExtensionCount = fd < 0 ? 0 : 2, .ppEnabledExtensionNames = export_extensions,
    };
    CHECK(vkCreateDevice(g->gpu, &device, NULL, &g->device));
    vkGetDeviceQueue(g->device, g->family, 0, &g->queue);
    if (fd >= 0) {
        g->export_fd = (PFN_vkGetMemoryFdKHR)vkGetDeviceProcAddr(g->device, "vkGetMemoryFdKHR");
        if (!g->export_fd)
            return 0;
    }
    return 1;
}

enum BufferUse { UPLOAD, READBACK, EXPORT_DMABUF };

static int create_buffer(Grade *g, Buffer *b, VkDeviceSize size, enum BufferUse use)
{
    const int external = use == EXPORT_DMABUF;
    b->size = size;
    VkExternalMemoryBufferCreateInfo external_info = {
        .sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_BUFFER_CREATE_INFO, .handleTypes = dma_buf,
    };
    VkBufferCreateInfo info = {
        .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = size,
        .pNext = external ? &external_info : NULL, .usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
        .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
    };
    CHECK(vkCreateBuffer(g->device, &info, NULL, &b->handle));
    VkMemoryRequirements req;
    VkPhysicalDeviceMemoryProperties mem;
    vkGetBufferMemoryRequirements(g->device, b->handle, &req);
    vkGetPhysicalDeviceMemoryProperties(g->gpu, &mem);
    VkMemoryPropertyFlags flags = external ? VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT :
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    // Avoid CPU reads from write-combined memory when a cached type is available.
    uint32_t index = mem.memoryTypeCount;
    for (uint32_t i = 0; i < mem.memoryTypeCount; ++i) {
        VkMemoryPropertyFlags available = mem.memoryTypes[i].propertyFlags;
        if (!(req.memoryTypeBits & (1u << i)) || (available & flags) != flags)
            continue;
        if (use != READBACK || (available & VK_MEMORY_PROPERTY_HOST_CACHED_BIT)) {
            index = i;
            break;
        }
        if (index == mem.memoryTypeCount)
            index = i;
    }
    if (index == mem.memoryTypeCount)
        return 0;
    // A dedicated buffer starts at byte zero and has no image tiling or padding.
    VkMemoryDedicatedAllocateInfo dedicated = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO, .buffer = b->handle,
    };
    VkExportMemoryAllocateInfo export_info = {
        .sType = VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO, .pNext = &dedicated,
        .handleTypes = dma_buf,
    };
    VkMemoryAllocateInfo alloc = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .allocationSize = req.size,
        .memoryTypeIndex = index, .pNext = external ? &export_info : NULL,
    };
    CHECK(vkAllocateMemory(g->device, &alloc, NULL, &b->memory));
    CHECK(vkBindBufferMemory(g->device, b->handle, b->memory, 0));
    if (!external)
        CHECK(vkMapMemory(g->device, b->memory, 0, size, 0, &b->map));
    return 1;
}

static int create_pipeline(Grade *g, const uint32_t *code, size_t len)
{
    VkDevice device = g->device;
    VkDescriptorSetLayoutBinding bindings[3];
    for (unsigned i = 0; i < 3; ++i)
        bindings[i] = (VkDescriptorSetLayoutBinding){
            .binding = i, .descriptorCount = 1, .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
            .stageFlags = VK_SHADER_STAGE_COMPUTE_BIT,
        };
    VkDescriptorSetLayoutCreateInfo descriptors = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        .bindingCount = 3, .pBindings = bindings,
    };
    CHECK(vkCreateDescriptorSetLayout(device, &descriptors, NULL, &g->bindings));
    VkDescriptorPoolSize size = { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 3 * SLOTS };
    VkDescriptorPoolCreateInfo pool = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
        .maxSets = SLOTS, .poolSizeCount = 1, .pPoolSizes = &size,
    };
    CHECK(vkCreateDescriptorPool(device, &pool, NULL, &g->descriptors));
    VkDescriptorSetAllocateInfo set = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
        .descriptorPool = g->descriptors, .descriptorSetCount = 1, .pSetLayouts = &g->bindings,
    };
    for (unsigned i = 0; i < SLOTS; ++i)
        CHECK(vkAllocateDescriptorSets(device, &set, &g->sets[i]));
    VkFenceCreateInfo fence = { .sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO };
    CHECK(vkCreateFence(device, &fence, NULL, &g->fence));
    VkPushConstantRange params = { VK_SHADER_STAGE_COMPUTE_BIT, 0, PARAM_BYTES };
    VkPipelineLayoutCreateInfo layout = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        .setLayoutCount = 1, .pSetLayouts = &g->bindings,
        .pushConstantRangeCount = 1, .pPushConstantRanges = &params,
    };
    CHECK(vkCreatePipelineLayout(device, &layout, NULL, &g->layout));
    VkShaderModuleCreateInfo shader = {
        .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, .codeSize = len, .pCode = code,
    };
    CHECK(vkCreateShaderModule(device, &shader, NULL, &g->shader));
    VkComputePipelineCreateInfo pipeline = {
        .sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, .layout = g->layout,
        .stage = {
            .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            .stage = VK_SHADER_STAGE_COMPUTE_BIT, .module = g->shader, .pName = "main",
        },
    };
    CHECK(vkCreateComputePipelines(device, VK_NULL_HANDLE, 1, &pipeline, NULL, &g->pipeline));
    VkCommandPoolCreateInfo commands = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, .queueFamilyIndex = g->family,
    };
    CHECK(vkCreateCommandPool(device, &commands, NULL, &g->pool));
    VkCommandBufferAllocateInfo cmd = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool = g->pool, .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount = 1,
    };
    CHECK(vkAllocateCommandBuffers(device, &cmd, &g->cmd));
    return 1;
}

static void free_buffer(VkDevice device, Buffer *b)
{
    if (b->map)
        vkUnmapMemory(device, b->memory);
    vkDestroyBuffer(device, b->handle, NULL);
    vkFreeMemory(device, b->memory, NULL);
}

void gp_vk_free(Grade *g)
{
    if (!g)
        return;
    VkDevice dev = g->device;
    if (dev) {
        vkDeviceWaitIdle(dev);
        vkDestroyFence(dev, g->fence, NULL);
        vkDestroyCommandPool(dev, g->pool, NULL);
        vkDestroyPipeline(dev, g->pipeline, NULL);
        vkDestroyShaderModule(dev, g->shader, NULL);
        vkDestroyPipelineLayout(dev, g->layout, NULL);
        vkDestroyDescriptorPool(dev, g->descriptors, NULL);
        vkDestroyDescriptorSetLayout(dev, g->bindings, NULL);
        free_buffer(dev, &g->input);
        free_buffer(dev, &g->nv12);
        for (unsigned i = 0; i < SLOTS; ++i)
            free_buffer(dev, &g->bgrx[i]);
        vkDestroyDevice(dev, NULL);
    }
    if (g->instance)
        vkDestroyInstance(g->instance, NULL);
    free(g);
}

static void bind_slot(Grade *g, unsigned slot)
{
    Buffer *out = &g->bgrx[slot];
    VkDescriptorBufferInfo buffers[] = {
        {g->input.handle, 0, g->input.size}, {out->handle, 0, out->size},
        {g->nv12.handle, 0, g->nv12.size},
    };
    VkWriteDescriptorSet writes[3];
    for (unsigned i = 0; i < 3; ++i)
        writes[i] = (VkWriteDescriptorSet){
            .sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
            .dstSet = g->sets[slot], .dstBinding = i, .descriptorCount = 1,
            .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .pBufferInfo = &buffers[i],
        };
    vkUpdateDescriptorSets(g->device, 3, writes, 0, NULL);
}

Grade *gp_vk_new(int fd, uint32_t w, uint32_t h, const uint32_t *code, size_t len)
{
    Grade *g = calloc(1, sizeof(*g));
    if (!g)
        return NULL;
    g->width = w;
    g->height = h;
    VkDeviceSize n = (VkDeviceSize)w * h;
    if (!create_device(g, fd) || !create_pipeline(g, code, len) ||
        !create_buffer(g, &g->input, n * 3 / 2, UPLOAD) ||
        !create_buffer(g, &g->nv12, n * 3 / 2, READBACK))
        goto fail;
    for (unsigned i = 0; i < SLOTS; ++i) {
        if (!create_buffer(g, &g->bgrx[i], n * 4, fd >= 0 ? EXPORT_DMABUF : READBACK))
            goto fail;
        bind_slot(g, i);
    }
    return g;
fail:
    gp_vk_free(g);
    return NULL;
}

int gp_vk_export(Grade *g, unsigned slot)
{
    if (!g->export_fd || slot >= SLOTS)
        return -1;
    VkMemoryGetFdInfoKHR info = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR,
        .memory = g->bgrx[slot].memory, .handleType = dma_buf,
    };
    int fd;
    if (g->export_fd(g->device, &info, &fd) != VK_SUCCESS)
        return -1;
    if (fcntl(fd, F_SETFD, FD_CLOEXEC) < 0) {
        close(fd);
        return -1;
    }
    return fd;
}

int gp_vk_run(Grade *g, unsigned slot, const void *params, const void *input,
              void *nv12, void *readback)
{
    if (slot >= SLOTS)
        return 0;
    Buffer *out = &g->bgrx[slot];
    memcpy(g->input.map, input, g->input.size);
    CHECK(vkResetCommandPool(g->device, g->pool, 0));
    VkCommandBufferBeginInfo begin = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
        .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
    };
    VkCommandBuffer cmd = g->cmd;
    CHECK(vkBeginCommandBuffer(cmd, &begin));
    if (out->released) {
        VkBufferMemoryBarrier acquire = {
            .sType = VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER,
            .dstAccessMask = VK_ACCESS_SHADER_WRITE_BIT,
            .srcQueueFamilyIndex = VK_QUEUE_FAMILY_EXTERNAL, .dstQueueFamilyIndex = g->family,
            .buffer = out->handle, .size = VK_WHOLE_SIZE,
        };
        vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,
                             VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, 0, 0, NULL, 1, &acquire, 0, NULL);
    }
    vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, g->pipeline);
    vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, g->layout, 0, 1, &g->sets[slot], 0, NULL);
    vkCmdPushConstants(cmd, g->layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, PARAM_BYTES, params);
    vkCmdDispatch(cmd, (g->width + 7) / 8, (g->height + 7) / 8, 1);
    VkMemoryBarrier barrier = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
        .srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT, .dstAccessMask = VK_ACCESS_HOST_READ_BIT,
    };
    VkBufferMemoryBarrier release = {
        .sType = VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER, .srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT,
        .srcQueueFamilyIndex = g->family, .dstQueueFamilyIndex = VK_QUEUE_FAMILY_EXTERNAL,
        .buffer = out->handle, .size = VK_WHOLE_SIZE,
    };
    vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_HOST_BIT,
                         0, 1, &barrier, g->export_fd ? 1 : 0, &release, 0, NULL);
    CHECK(vkEndCommandBuffer(cmd));
    VkSubmitInfo submit = {
        .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &cmd,
    };
    CHECK(vkResetFences(g->device, 1, &g->fence));
    CHECK(vkQueueSubmit(g->queue, 1, &submit, g->fence));
    CHECK(vkWaitForFences(g->device, 1, &g->fence, VK_TRUE, UINT64_MAX));
    out->released = g->export_fd != NULL;
    memcpy(nv12, g->nv12.map, g->nv12.size);
    if (readback && out->map)
        memcpy(readback, out->map, out->size);
    return 1;
}
