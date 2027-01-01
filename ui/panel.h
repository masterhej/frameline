#pragma once

#include "camera.h"
#include <nuski/ui/desktop_controls.h>
#include <nuski/ui/overlays.h>
#include <nuski/ui/text_controls.h>

namespace frameline {

void style(nuski::ui::UiContext& context);
std::unique_ptr<nuski::ui::ModalDialog> messageDialog(std::string title, std::string text);

class Indicator;

class Panel final : public nuski::ui::OverlayStack {
public:
    explicit Panel(std::function<void(Args)> send);
    void update(const std::optional<Status>& status);
    void busy(const std::string& action);
    void report(nuski::ui::UiContext& context, std::string title, std::string text);
    void setDiagnosing(bool active);
    void flushEdits();

private:
    using Label = nuski::ui::Label;
    using Button = nuski::ui::Button;
    using Row = nuski::ui::FlexBox;
    using Segments = nuski::ui::SegmentedControl;

    void header(Row&);
    void overview(Row&);
    void settings(Row&);
    void outputs(Row&);
    void footer(Row&);
    void adjust(Row&, std::string label, std::string flag, float low, float high,
                float initial, float Status::*field);
    void syncSettings(const Status&);
    void stop();
    void change(const std::string& flag, std::string value);
    void preset(Args args);

    const std::function<void(Args)> send_;
    struct Adjustment {
        nuski::ui::Slider* slider;
        float Status::*field;
    };
    std::vector<Adjustment> adjustments_;
    std::map<std::string, std::string> edits_;
    nuski::EventLoop::TimerId debounce_{};
    bool syncing_{}, closed_{}, online_{};
    Indicator *daemon_{}, *camera_{};
    Label *model_{}, *details_{}, *shutterState_{}, *summary_{};
    Label *fps_{}, *bitrate_{}, *latency_{}, *backend_{}, *pipewire_{}, *obs_{}, *v4l2_{};
    Button *diagnostics_{}, *shutter_{}, *restart_{}, *stop_{};
    Segments *mode_{}, *rotation_{};
    nuski::ui::ToggleSwitch* mirror_{};
    Row* controls_{};
};

} // namespace frameline
