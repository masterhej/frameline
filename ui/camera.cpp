#include "camera.h"

#include <nuski/core/ipc.h>
#include <cstdlib>

namespace frameline {
namespace {
using namespace nuski::core;

const JsonValue& field(const JsonValue& value, const char* key) {
    static const JsonValue missing;
    if (auto* obj = value.getIf<JsonValue::Object>()) {
        if (auto it = obj->find(key); it != obj->end()) return it->second;
    }
    return missing;
}

std::string str(const JsonValue& value, const char* key) {
    if (auto* s = field(value, key).getIf<std::string>()) return *s;
    return {};
}

double number(const JsonValue& value, const char* key, double fallback = 0) {
    const auto& n = field(value, key);
    if (auto* d = n.getIf<double>()) return *d;
    if (auto* i = n.getIf<std::int64_t>()) return static_cast<double>(*i);
    return fallback;
}

int integer(const JsonValue& value, const char* key, int fallback = 0) {
    auto* n = field(value, key).getIf<std::int64_t>();
    return n && *n >= 0 && *n <= INT32_MAX ? static_cast<int>(*n) : fallback;
}
} // namespace

std::optional<Status> parseStatus(const nuski::core::JsonValue& response) {
    if (str(response, "ok") != "status") return {};
    const auto& s = field(response, "status");
    const auto& grade = field(s, "grade");
    const auto& stats = field(s, "stats");
    const auto& telemetry = field(s, "telemetry");
    auto* privacy = field(s, "privacy").getIf<bool>();
    auto* always = field(s, "always_on").getIf<bool>();
    auto* mirror = field(grade, "mirror").getIf<bool>();
    if (!privacy || !always || !mirror) return {};

    Status out;
    out.camera = str(s, "camera_state");
    out.output = str(s, "output_state");
    if (out.camera.empty() || out.output.empty()) return {};
    out.backend = str(s, "backend");
    out.model = str(telemetry, "model_name");
    out.battery = integer(telemetry, "battery_percent", -1);
    if (auto* usb = field(telemetry, "usb_power_connected").getIf<bool>()) out.usbPower = *usb;
    out.resolution = str(s, "res");
    out.fov = str(s, "fov");
    out.protocol = str(s, "protocol");
    out.privacy = *privacy;
    out.alwaysOn = *always;
    out.mirror = *mirror;
    out.rotation = integer(grade, "rotate_deg");
    out.zoom = number(grade, "zoom", 1);
    out.exposure = number(grade, "exposure_ev");
    out.sharpness = number(grade, "cas");
    out.deband = number(grade, "deband");
    out.fps = number(stats, "fps");
    out.bitrate = number(stats, "bitrate_mbps");
    out.latency = number(stats, "decode_grade_p50_ms");
    out.pipewire = integer(s, "pipewire_consumers");
    out.obs = integer(s, "obs_plugin_consumers");
    out.v4l2 = integer(s, "v4l2_consumers");
    return out;
}

std::optional<Status> readStatus() {
    using namespace nuski::core;
    const char* dir = std::getenv("XDG_RUNTIME_DIR");
    LocalSocket socket;
    if (!dir || !*dir || !socket.connect(Path(dir) / "frameline.sock", Framing::Newline, 500))
        return {};
    if (!socket.sendJson(JsonValue::Object{{"cmd", "status"}}, 500)) return {};
    auto response = socket.receiveJson(1000);
    return response ? parseStatus(*response) : std::nullopt;
}

Result execute(const Path& bin, const Args& args) {
    // Use the CLI's read/merge/validate path so a single changed slider never
    // overwrites unrelated camera settings. Service actions retain the shell's
    // startup, shutdown and logging behavior.
    bool service = args.front().starts_with("--");
    nuski::core::ProcessSpec spec;
    spec.executable = bin / (service ? "frameline-service" : "frameline");
    spec.arguments = args;
    if (service) spec.arguments.insert(spec.arguments.begin(), "--quiet");
    spec.timeoutMs = service || args.front() == "doctor" ? 20000 : 5000;
    std::string error;
    auto output = nuski::core::Process::exec(spec, &error);
    if (!output) return {false, error};
    if (output->timedOut) return {false, "The command timed out."};
    return {output->exitCode == 0, output->stdoutData + output->stderrData};
}

std::string diagnostics(const Path& bin) {
    auto status = execute(bin, {"status"});
    return status.text + "\n" + execute(bin, {"doctor"}).text;
}

} // namespace frameline
