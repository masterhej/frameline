#pragma once

#include <nuski/core/json.h>
#include <nuski/core/process.h>

namespace frameline {

using Args = nuski::core::Arguments;
using Path = std::filesystem::path;

// Only the fields displayed by the panel. No device serials or network addresses.
struct Status {
    std::string camera, output, model, backend, resolution, fov, protocol;
    int battery = -1;
    bool usbPower{}, privacy{}, alwaysOn{}, mirror{};
    int rotation{};
    float zoom{1}, exposure{}, sharpness{}, deband{};
    float fps{}, bitrate{}, latency{};
    int pipewire{}, obs{}, v4l2{};
};

std::optional<Status> parseStatus(const nuski::core::JsonValue& response);
std::optional<Status> readStatus();

struct Result {
    bool ok;
    std::string text;
};

Result execute(const Path& bin, const Args& args);
std::string diagnostics(const Path& bin);

} // namespace frameline
