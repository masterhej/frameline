#include "panel.h"

#include <nuski/agent/test_harness.h>
#include <iostream>

using namespace frameline;
using namespace nuski;

namespace {
void check(bool ok, const std::string& message) {
    if (!ok) throw std::runtime_error(message);
}

Status liveStatus() {
    auto response = core::JsonValue::parse(R"({
        "ok":"status", "status":{
            "camera_state":"Live", "output_state":"Live", "privacy":false, "always_on":false,
            "protocol":"rtsp", "fov":"linear", "res":"p1080", "backend":"vaapi+vulkan",
            "pipewire_consumers":1, "obs_plugin_consumers":1, "v4l2_consumers":0,
            "grade":{"mirror":false, "rotate_deg":0, "exposure_ev":0.15, "zoom":1.2, "cas":0.55, "deband":0.45},
            "telemetry":{"model_name":"HERO13 Black", "battery_percent":94, "usb_power_connected":true},
            "stats":{"fps":29.97, "bitrate_mbps":5.98, "decode_grade_p50_ms":6.92}
        }
    })");
    auto status = parseStatus(response.value());
    check(status && status->battery == 94 && status->obs == 1, "Decode status");
    check(!parseStatus(core::JsonValue::Object{{"ok", "error"}}), "Reject IPC error");
    response->getIf<core::JsonValue::Object>()->at("status").getIf<core::JsonValue::Object>()->erase("privacy");
    check(!parseStatus(*response), "Never guess the shutter state");
    return *status;
}

void testControls(agent::AgentHarness& h, Panel& panel, std::vector<Args>& commands) {
    auto click = [&](std::string id, Args expected) {
        h.act({{"semanticId", id}}, "click");
        check(commands.size() == 1 && commands.front() == expected, "Unexpected command from " + id);
        commands.clear();
    };
    auto status = liveStatus();
    check(commands.empty(), "Rendering must not send changes");
    click("privacy/shutter", {"privacy", "on"});
    status.privacy = true;
    status.output = "Privacy";
    status.mirror = status.alwaysOn = true;
    status.rotation = 90;
    panel.update(status);
    check(h.settle() && commands.empty(), "Status refresh must not set camera options");
    check(panel.find("stats/fps")->accessibleName == "—", "Hide stale frame rate");
    click("privacy/shutter", {"privacy", "off"});
    click("camera/mirror", {"set", "--mirror", "off"});
    dynamic_cast<ui::SegmentedControl&>(*panel.find("camera/mode")).select(0);
    dynamic_cast<ui::SegmentedControl&>(*panel.find("camera/rotation")).select(3);
    check(commands == std::vector<Args>{{"set", "--always-on", "off"}, {"set", "--rotate", "270"}},
          "Streaming and rotation commands");
    commands.clear();
    click("preset/close", {"set", "--zoom", "1.2", "--deband", "0.45", "--cas", "0.55"});
    click("preset/studio", {"set", "--zoom", "1.0", "--pan-x", "0.0", "--pan-y", "0.0",
        "--deband", "0.45", "--cas", "0.45", "--exposure", "0.0", "--contrast", "1.0", "--saturation", "1.0"});
    auto& zoom = dynamic_cast<ui::Slider&>(*panel.find("grade/zoom"));
    zoom.setValue(1.12f);
    zoom.setValue(1.16f);
    panel.update(status);
    h.advanceClock(150);
    check(commands == std::vector<Args>{{"set", "--zoom", "1.16"}}, "Debounce slider changes");
    commands.clear();
    click("diagnostics", {"doctor"});
    click("setup", {"--enable-system"});
    click("daemon/restart", {"--restart"});
    h.act({{"semanticId", "daemon/stop"}}, "click");
    check(panel.top() && commands.empty(), "Stop requires confirmation");
    dynamic_cast<ui::ModalDialog&>(*panel.top()).reject();
    check(h.settle() && commands.empty(), "Cancel stop");
    h.act({{"semanticId", "daemon/stop"}}, "click");
    dynamic_cast<ui::ModalDialog&>(*panel.top()).accept();
    check(h.settle() && commands == std::vector<Args>{{"--stop"}}, "Confirm stop");
    commands.clear();
    panel.update({});
    check(h.settle(), "Offline panel");
    click("daemon/restart", {"--start"});
    check(!panel.find("privacy/shutter")->interactive() && !zoom.interactive(), "Unavailable daemon");
}
} // namespace

int main(int argc, char** argv) {
    try {
        auto font = gfx::defaultSystemFont().value();
        std::vector<Args> commands;
        auto root = std::make_unique<Panel>([&](Args args) { commands.push_back(std::move(args)); });
        auto& panel = *root;
        agent::AgentHarness h(std::move(root), gfx::FontFace::loadFile(font.path, font.face_index).value(),
                              920, 714);
        style(h.context());
        panel.update(liveStatus());
        check(h.settle(), "Settle panel");
        if (argc == 3 && std::string_view(argv[1]) == "--current") {
            auto status = readStatus();
            check(status.has_value(), "No daemon status");
            panel.update(status);
            check(h.settle() && h.bridge().screenshot(argv[2]), "Capture current panel");
            return 0;
        }
        if (argc == 2) check(h.bridge().screenshot(argv[1]), "Capture panel");
        auto audit = h.audit({.strictSemanticIds = true, .checkDuplicateSemanticIds = true});
        if (!audit.passed) std::cerr << audit.toJson().serialize(2) << '\n';
        testControls(h, panel, commands);
        check(audit.passed, "Panel audit failed");
        panel.update(liveStatus());
        for (int width : {480, 560, 680, 795, 816, 1080}) {
            double scale = width == 560 ? 1.25 : width == 816 ? 2 : 1;
            h.call("view.configure", {{"width", width}, {"height", 720}, {"scale", scale}});
            check(h.settle() && h.bridge().viewportWidth() == unsigned(width), "Resize panel");
            auto report = h.audit({.strictSemanticIds = true, .checkDuplicateSemanticIds = true});
            if (!report.passed) std::cerr << report.toJson().serialize(2) << '\n';
            check(report.passed, "Panel audit failed at " + std::to_string(width));
        }
        std::cout << "Frameline panel passed\n";
    } catch (const std::exception& error) {
        std::cerr << error.what() << '\n';
        return 1;
    }
}
