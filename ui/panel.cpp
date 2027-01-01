#include "panel.h"

#include <nuski/ui/icons.h>
#include <nuski/ui/scroll_area.h>

#include <cctype>
#include <cmath>
#include <iomanip>
#include <sstream>

namespace frameline {
using namespace nuski;
using namespace nuski::ui;

namespace {
constexpr Color accent{82, 194, 255};
constexpr Color green{68, 219, 162};
constexpr Color amber{255, 188, 94};
constexpr Color muted{161, 177, 194};
constexpr Color cyanGlass{25, 78, 118};

std::string decimal(float value, int precision = 2) {
    std::ostringstream s;
    s << std::fixed << std::setprecision(precision) << value;
    return s.str();
}

std::string svg(std::string_view paths) {
    return "<svg viewBox='0 0 24 24' fill='none' stroke='white' stroke-width='1.8' "
           "stroke-linecap='round' stroke-linejoin='round'>" + std::string(paths) + "</svg>";
}

const auto pulse = svg("<path d='M2 12H7L10 4L14 20L17 12H22'/>");
const auto shield = svg("<path d='M12 2L21 6V11C21 16 16 20 12 22C8 20 3 16 3 11V6Z'/>"
                        "<path d='M8 12L11 15L16 9'/>");
const auto cameraIcon = svg("<rect x='2' y='5' width='14' height='14' rx='3'/><path d='M16 10L22 6V18L16 14'/>");
const auto sliders = svg("<path d='M3 6H6M12 6H21M3 12H13M19 12H21M3 18H6M12 18H21'/>"
                         "<circle cx='9' cy='6' r='2.5'/><circle cx='16' cy='12' r='2.5'/><circle cx='9' cy='18' r='2.5'/>");
const auto outputsIcon = svg("<rect x='2' y='3' width='20' height='14' rx='2'/><path d='M8 21H16M12 17V21'/>");
const auto stopIcon = svg("<rect x='5' y='5' width='14' height='14' rx='2'/>");
const auto crop = svg("<path d='M3 9V4H8M16 4H21V9M21 15V20H16M8 20H3V15'/><circle cx='12' cy='12' r='3'/>");
const auto sparkle = svg("<path d='M10 4L12 11L19 13L12 15L10 22L8 15L1 13L8 11Z"
                         "M19 2V8M16 5H22'/>");

class Title final : public Label {
public:
    Title(std::string name, float size, std::string_view icon = {})
        : Label(std::move(name), size) {
        if (!icon.empty()) {
            auto data = std::string(icon);
            mask_.setProvider(data, [data](unsigned px) { return icons::render(data, px); });
        }
    }
    SizeF measure(float w, float h) override {
        auto size = Label::measure(w, h);
        if (mask_) size.width += 29;
        return size;
    }
    void paint(Painter& p, UiContext& c) override {
        auto b = bounds;
        if (mask_) {
            mask_.draw(p, c, {b.x, b.y + b.height / 2 - 10, 20, 20}, accent);
            b.x += 29;
            b.width -= 29;
        }
        textTruncated = c.text(p, b, accessibleName, c.theme.text, fontSize, false, true, 650);
    }
private:
    IconMask mask_;
};

} // namespace

class Indicator final : public Label {
public:
    Indicator() : Label("", 13, true) {}
    Color tint{muted};
    SizeF measure(float w, float h) override {
        auto size = Label::measure(w, h);
        size.width += 18;
        return size;
    }
    void paint(Painter& p, UiContext& c) override {
        const float cy = bounds.y + bounds.height / 2;
        c.fill(p, {bounds.x, cy - 4, 8, 8}, tint, 4);
        textTruncated = c.text(p, {bounds.x + 16, bounds.y, bounds.width - 16, bounds.height},
                               accessibleName, tint, fontSize, false, true, 550);
    }
};

namespace {
void indicate(Indicator& label, std::string text, Color color) {
    label.accessibleName = std::move(text);
    label.tint = color;
}

class Card final : public FlexBox {
public:
    explicit Card(Direction direction = Direction::Column, float gap = 0, float padding = 0)
        : FlexBox(direction, gap, padding) {}
    void paint(Painter& p, UiContext& c) override {
        c.surface(p, bounds, c.theme.surface, 14, c.theme.border);
    }
};

// Match the desktop icon's viewfinder and glass, using logical pixels at every scale.
class LensMark final : public Widget {
public:
    LensMark() { preferred = {36, 36}; }
    void paint(Painter& p, UiContext& c) override {
        for (float x : {bounds.x + 2, bounds.x + 32}) {
            for (float y : {bounds.y + 2, bounds.y + 32}) {
                c.fill(p, {x, y == bounds.y + 2 ? y : y - 7, 2.5f, 9.5f}, accent, 1);
                c.fill(p, {x == bounds.x + 2 ? x : x - 7, y, 9.5f, 2.5f}, accent, 1);
            }
        }
        c.outline(p, inset(bounds, 8, 8), accent, 10, 2);
        c.gradientFill(p, inset(bounds, 12, 12), accent, cyanGlass, 6);
        c.fill(p, {bounds.x + 14, bounds.y + 13, 4, 4}, {225, 249, 255}, 2);
    }
};

class Device final : public Widget {
public:
    Device() { preferred = {152, 96}; flexShrink = 0; }
    void paint(Painter& p, UiContext& c) override {
        float x = bounds.x + 9, y = bounds.y + 7;
        c.fill(p, {x + 2, y + 6, 134, 82}, {5, 10, 16, 150}, 14);
        c.fill(p, {x + 16, y - 3, 28, 6}, {93, 108, 124}, 3);
        c.gradientFill(p, {x, y, 134, 82}, {59, 72, 86}, {22, 29, 39}, 13);
        c.outline(p, {x, y, 134, 82}, {101, 123, 142}, 13);
        c.surface(p, {x + 9, y + 12, 51, 49}, {10, 15, 22}, 6, {75, 86, 99});
        c.gradientFill(p, {x + 13, y + 16, 43, 41}, {39, 59, 74}, {16, 25, 37}, 3);
        c.text(p, {x + 13, y + 16, 43, 41}, "13", {168, 195, 212}, 21, true, true, 650);
        for (int i = 0; i < 4; ++i)
            c.fill(p, {x + 69 + i * 8, y + 67, 7, 5}, {63, std::uint8_t(125 + i * 27), 231}, 1);
        c.surface(p, {x + 65, y + 4, 63, 57}, {13, 18, 25}, 11, {83, 100, 115});
        RectF lens{x + 71, y + 7, 51, 51};
        c.gradientFill(p, lens, {110, 132, 149}, {27, 33, 42}, 26);
        c.fill(p, inset(lens, 2, 2), {5, 11, 19}, 24);
        c.gradientFill(p, inset(lens, 6, 6), {42, 112, 154}, {13, 22, 48}, 20);
        c.outline(p, inset(lens, 10, 10), {38, 66, 100}, 16, 2);
        c.gradientFill(p, inset(lens, 13, 13), {8, 14, 26}, {38, 82, 121}, 13);
        c.fill(p, inset(lens, 17, 17), {3, 9, 18}, 9);
        c.fill(p, {lens.x + 12, lens.y + 9, 11, 7}, {192, 231, 255, 154}, 4);
        c.fill(p, {lens.x + 31, lens.y + 30, 4, 4}, {75, 195, 250}, 2);
        for (int i = 0; i < 5; ++i)
            c.fill(p, {x + 15 + i * 5, y + 68, 2.5f, 2.5f}, {8, 13, 22}, 1.25f);
    }
};

// Measure wrapped details at the space left after the illustration and shutter.
class DeviceRow final : public FlexBox {
public:
    Device& device = emplace<Device>();
    FlexBox& labels = emplace<FlexBox>(Direction::Column, 4);
    FlexBox& privacy = emplace<FlexBox>(Direction::Column, 8);
    Label* details{};

    DeviceRow() {
        insets = {20, 17, 24, 17};
        labels.flexGrow = 1;
        labels.preferred.width = 1;
        privacy.flexShrink = 0;
        privacy.align = Align::Center;
        privacy.justify = Justify::SpaceBetween;
    }
    SizeF measure(float w, float h) override {
        configure(w);
        return FlexBox::measure(w, h);
    }
    void arrange(RectF b) override {
        configure(b.width);
        FlexBox::arrange(b);
    }
private:
    void configure(float width) {
        const bool stack = width < 505;
        direction = stack ? Direction::Column : Direction::Row;
        gap = stack ? 12 : 20;
        align = stack ? Align::Stretch : Align::Center;
        privacy.direction = stack ? Direction::Row : Direction::Column;
        privacy.justify = stack ? Justify::SpaceBetween : Justify::Center;
        device.visible = width >= 750;
        float column = width - insets.left - insets.right;
        if (device.visible) column -= device.preferred.width + gap;
        if (!stack) column -= 166 + gap;
        details->maxSize.width = std::max(1.f, column);
    }
};

FlexBox& row(Widget& parent, float gap = 10) {
    auto& line = parent.emplace<FlexBox>(Direction::Row, gap);
    line.align = Align::Center;
    return line;
}

Button& button(Widget& parent, std::string id, std::string caption, std::string_view icon,
               ButtonVariant variant, std::function<void()> click) {
    auto& b = parent.emplace<Button>(std::move(caption), variant);
    b.semanticId = id;
    if (!icon.empty()) {
        b.iconSize = 17;
        b.setMaskProvider(id, [data = std::string(icon)](unsigned px) { return icons::render(data, px); });
    }
    b.keep(b.clicked.connect(std::move(click)));
    return b;
}

Label& metric(Widget& parent, const char* title, const char* id, bool first = false) {
    if (!first) parent.emplace<Divider>().preferred.height = 36;
    auto& column = parent.emplace<FlexBox>(Direction::Column, 3);
    column.flexGrow = 1;
    column.preferred.width = 1;
    column.emplace<Label>(title, 13, true);
    auto& value = column.emplace<Title>("", 17);
    value.semanticId = id;
    return value;
}

Label& count(Widget& parent, const char* title, const char* id) {
    auto& group = row(parent, 7);
    group.emplace<Label>(title, 14, true);
    auto& value = group.emplace<Title>("0", 15);
    value.semanticId = id;
    return value;
}

FlexBox& section(Widget& parent, const char* title, std::string_view icon) {
    auto& card = parent.emplace<Card>(Direction::Column, 12, 20);
    card.preferred.width = 375;
    card.flexGrow = 1;
    card.emplace<Title>(title, 17, icon);
    card.emplace<Divider>();
    return card;
}

FlexBox& setting(Widget& parent, const char* name) {
    auto& line = row(parent);
    line.preferred.height = 34;
    line.emplace<Label>(name).flexGrow = 1;
    return line;
}

std::string description(const Status& s) {
    if (s.privacy) return "Apps see the privacy slate.";
    if (s.camera == "Absent") return "Connect your GoPro via USB and turn it on.";
    if (s.camera == "Cooling") return "Waiting for the camera to cool down.";
    if (s.output == "Fault") return "Recovering the connection to your camera.";
    auto res = s.resolution == "p720" ? "720p" : "1080p";
    std::string detail = std::string(res) + "   ·   " + (s.protocol == "ts" ? "UDP" : "RTSP");
    auto fov = s.fov;
    if (!fov.empty()) {
        fov.front() = static_cast<char>(std::toupper(static_cast<unsigned char>(fov.front())));
        detail += "   ·   " + (fov == "Superview" ? "SuperView" : fov);
    }
    if (s.battery >= 0) detail += "   ·   " + std::to_string(s.battery) + "% battery";
    if (s.usbPower) detail += "   ·   USB power";
    return detail;
}

std::string pipeline(const Status& s) {
    if (s.backend == "vaapi+vulkan") return "VA-API + Vulkan";
    if (s.backend == "vaapi+cpu") return "VA-API + CPU";
    if (s.backend == "cpu+vulkan") return "CPU + Vulkan";
    if (s.backend == "cpu") return "CPU";
    return s.backend == "idle" ? "Idle" : s.backend;
}

std::string displayValue(const std::string& flag, float v) {
    if (flag == "--zoom") return decimal(v) + "×";
    if (flag == "--exposure") return decimal(v) + " EV";
    return std::to_string(std::lround(100 * v)) + "%";
}
} // namespace

void style(UiContext& c) {
    auto t = themeTokens(Theme::Midnight);
    t.window = {13, 18, 26};
    t.surface = {23, 31, 42};
    t.surfaceRaised = {33, 44, 59};
    t.surfaceHover = {44, 59, 78};
    t.surfacePressed = {25, 44, 64};
    t.surfaceSunken = {12, 19, 28};
    t.border = t.divider = {45, 58, 74};
    t.borderStrong = {104, 128, 152};
    t.button = t.surfaceRaised;
    t.text = t.buttonText = {239, 245, 251};
    t.textSecondary = muted;
    t.accent = t.link = t.focusRing = accent;
    t.onAccent = {5, 26, 42};
    t.accentHover = {125, 214, 255};
    t.accentPressed = {51, 163, 228};
    t.selection = {24, 61, 89};
    t.onSelection = {174, 222, 255};
    c.followSystemTheme = false;
    c.setTheme(t);
    c.setButtonStyle(ButtonStylePreset::ModernFlat);
}

Panel::Panel(std::function<void(Args)> send) : send_(std::move(send)) {
    semanticId = "frameline";
    accessibleName = "Frameline";
    auto& page = emplace<Row>(Direction::Column);
    header(page);
    auto& scroll = page.emplace<ScrollArea>();
    scroll.semanticId = "panel";
    scroll.flexGrow = 1;
    auto& body = scroll.emplace<Row>(Direction::Column, 16);
    body.insets = {22, 0, 22, 16};
    overview(body);
    settings(body);
    outputs(body);
    footer(page);
    update({});
}

void Panel::header(Row& page) {
    auto& bar = row(page, 12);
    bar.insets = {22, 17, 22, 17};
    bar.flexShrink = 0;
    bar.emplace<LensMark>();
    bar.emplace<Title>("Frameline", 23).flexGrow = 1;
    daemon_ = &bar.emplace<Indicator>();
    daemon_->semanticId = "daemon/status";
    diagnostics_ = &button(bar, "diagnostics", "Diagnostics", pulse, ButtonVariant::Outline,
                           [this] { send_({"doctor"}); });
}

void Panel::overview(Row& body) {
    auto& card = body.emplace<Card>();
    auto& hero = card.emplace<DeviceRow>();
    auto& labels = hero.labels;
    camera_ = &labels.emplace<Indicator>();
    camera_->semanticId = "camera/status";
    model_ = &labels.emplace<Title>("", 24);
    model_->semanticId = "camera/model";
    details_ = &labels.emplace<Label>("", 14, true);
    details_->semanticId = "camera/details";
    details_->wordWrap = true;

    hero.details = details_;
    auto& privacy = hero.privacy;
    shutterState_ = &privacy.emplace<Label>("", 13, true);
    shutterState_->semanticId = "privacy/state";
    shutter_ = &button(privacy, "privacy/shutter", "", shield, ButtonVariant::Primary, [this] {
        shutter_->setLoading(true);
        send_({"privacy", closed_ ? "off" : "on"});
    });
    shutter_->preferred = {166, 38};

    card.emplace<Divider>();
    auto& stats = card.emplace<Row>(Direction::Row, 20);
    stats.wrap = true;
    stats.insets = {24, 14, 24, 16};
    auto& stream = row(stats, 18);
    auto& processing = row(stats, 18);
    stream.preferred.width = processing.preferred.width = 310;
    stream.flexGrow = processing.flexGrow = 1;
    fps_ = &metric(stream, "Frame rate", "stats/fps", true);
    bitrate_ = &metric(stream, "Bitrate", "stats/bitrate");
    latency_ = &metric(processing, "Latency (p50)", "stats/latency", true);
    latency_->tooltip = "Median decode and grading time";
    backend_ = &metric(processing, "Pipeline", "stats/backend");
}

void Panel::settings(Row& body) {
    controls_ = &body.emplace<Row>(Direction::Row, 16);
    controls_->wrap = true;
    auto& framing = section(*controls_, "Camera settings", cameraIcon);
    auto& stream = setting(framing, "Streaming");
    mode_ = &stream.emplace<Segments>(Args{"On demand", "Always on"});
    mode_->semanticId = "camera/mode";
    mode_->accessibleName = "Streaming mode";
    mode_->preferred.width = 218;
    mode_->keep(mode_->changed.connect([this](size_t i) {
        if (!syncing_) send_({"set", "--always-on", i ? "on" : "off"});
    }));

    auto& rotate = setting(framing, "Rotation");
    rotation_ = &rotate.emplace<Segments>(Args{"0°", "90°", "180°", "270°"});
    rotation_->semanticId = "camera/rotation";
    rotation_->accessibleName = "Rotation";
    rotation_->preferred.width = 218;
    rotation_->keep(rotation_->changed.connect([this](size_t i) {
        if (!syncing_) send_({"set", "--rotate", std::to_string(90 * i)});
    }));

    auto& flip = setting(framing, "Mirror horizontally");
    mirror_ = &flip.emplace<ToggleSwitch>("Mirror horizontally");
    mirror_->semanticId = "camera/mirror";
    mirror_->showLabel = false;
    mirror_->keep(mirror_->toggled.connect([this](bool checked) {
        if (!syncing_) send_({"set", "--mirror", checked ? "on" : "off"});
    }));
    adjust(framing, "Zoom", "--zoom", 1, 1.4f, 1, &Status::zoom);

    auto& image = section(*controls_, "Image tuning", sliders);
    auto& presets = row(image);
    auto& studio = button(presets, "preset/studio", "Studio Crisp", sparkle, ButtonVariant::Tonal, [this] {
        preset({"set", "--zoom", "1.0", "--pan-x", "0.0", "--pan-y", "0.0",
                "--deband", "0.45", "--cas", "0.45", "--exposure", "0.0",
                "--contrast", "1.0", "--saturation", "1.0"});
    });
    studio.tooltip = "Center the frame, reset exposure and color, and set deband and sharpness to 45%";
    auto& close = button(presets, "preset/close", "Close Framing", crop, ButtonVariant::Tonal, [this] {
        preset({"set", "--zoom", "1.2", "--deband", "0.45", "--cas", "0.55"});
    });
    close.tooltip = "1.20× zoom with 45% deband and 55% sharpness";
    studio.flexGrow = close.flexGrow = 1;
    studio.preferred = close.preferred = {1, 34};
    adjust(image, "Sharpness", "--cas", 0, 1, .45f, &Status::sharpness);
    adjust(image, "Deband", "--deband", 0, 1, .45f, &Status::deband);
    adjust(image, "Exposure", "--exposure", -2, 2, 0, &Status::exposure);
}

void Panel::adjust(Row& parent, std::string name, std::string flag, float low, float high,
                   float initial, float Status::*field) {
    auto& line = row(parent, 6);
    line.preferred.height = 34;
    line.emplace<Label>(name).preferred.width = 80;
    auto& slider = line.emplace<Slider>(low, high, initial, .01f);
    slider.accessibleName = name;
    slider.semanticId = "grade/" + flag.substr(2);
    slider.flexGrow = 1;
    auto& value = line.emplace<Label>(displayValue(flag, initial), 13, true);
    value.preferred.width = 66;
    value.flexShrink = 0;
    slider.keep(slider.valueChanged.connect([this, flag, &value](float v) {
        value.accessibleName = displayValue(flag, v);
        if (!syncing_) change(flag, decimal(v));
    }));
    adjustments_.push_back({&slider, field});
}

void Panel::change(const std::string& flag, std::string value) {
    edits_[flag] = std::move(value);
    auto* loop = contextPtr()->loop;
    if (!loop) return flushEdits();
    if (debounce_) loop->cancelTimer(debounce_);
    debounce_ = loop->addTimer(120, false, [panel = WeakRef<Panel>(*this)] {
        panel.invoke([](Panel& p) { p.debounce_ = 0; p.flushEdits(); });
    });
}

void Panel::flushEdits() {
    if (edits_.empty()) return;
    Args args{"set"};
    for (const auto& [flag, value] : edits_) args.insert(args.end(), {flag, value});
    edits_.clear();
    send_(std::move(args));
}

void Panel::preset(Args args) {
    flushEdits();
    send_(std::move(args));
}

void Panel::outputs(Row& body) {
    auto& line = body.emplace<Card>(Direction::Row, 20);
    line.align = Align::Center;
    line.wrap = true;
    line.insets = {20, 14, 20, 14};
    line.emplace<Title>("Consumers", 16, outputsIcon).flexGrow = 1;
    auto& counts = row(line, 20);
    pipewire_ = &count(counts, "PipeWire", "consumers/pipewire");
    obs_ = &count(counts, "OBS", "consumers/obs");
    v4l2_ = &count(counts, "V4L2", "consumers/v4l2");
    button(line, "setup", "Set up V4L2 & USB", icons::settings, ButtonVariant::Outline,
           [this] { send_({"--enable-system"}); }).tooltip = "Enable Discord support and the GoPro USB rule";
}

void Panel::footer(Row& page) {
    page.emplace<Divider>();
    auto& bar = row(page, 8);
    bar.insets = {22, 12, 22, 12};
    bar.justify = Justify::End;
    bar.wrap = true;
    bar.flexShrink = 0;
    summary_ = &bar.emplace<Label>("", 13, true);
    summary_->semanticId = "camera/summary";
    summary_->flexGrow = 1;
    summary_->flexShrink = 0;
    auto& actions = row(bar, 8);
    restart_ = &button(actions, "daemon/restart", "Restart daemon", icons::refresh, ButtonVariant::Ghost,
                       [this] { flushEdits(); send_({online_ ? "--restart" : "--start"}); });
    stop_ = &button(actions, "daemon/stop", "Stop daemon", stopIcon, ButtonVariant::Outline,
                    [this] { stop(); });
    restart_->flexShrink = stop_->flexShrink = 0;
}

void Panel::stop() {
    auto dialog = std::make_unique<ConfirmDialog>("Stop camera daemon?",
        "Streaming will stop for every connected app.", "Stop daemon", ConfirmationKind::Destructive);
    dialog->semanticId = "stop";
    dialog->keep(dialog->finished.connect([this](bool ok) {
        if (ok) send_({"--stop"});
    }));
    push(std::move(dialog), *contextPtr());
}

void Panel::busy(const std::string& action) {
    if (action == "--stop") stop_->setLoading(true);
    else restart_->setLoading(true);
    indicate(*daemon_, action == "--stop" ? "Stopping" : "Connecting", accent);
    summary_->accessibleName = action == "--stop" ? "Stopping camera…" : "Starting camera daemon…";
    controls_->states.enabled = shutter_->states.enabled = false;
    restart_->states.enabled = stop_->states.enabled = false;
    requestFrame();
}

void Panel::syncSettings(const Status& s) {
    // Programmatic changes emit the same Nuski signals as keyboard and pointer input.
    syncing_ = true;
    mode_->select(s.alwaysOn);
    rotation_->select(s.rotation / 90);
    mirror_->setChecked(s.mirror);
    if (edits_.empty()) {
        for (const auto& [slider, field] : adjustments_)
            if (!slider->states.pressed) slider->setValue(s.*field);
    }
    syncing_ = false;
}

void Panel::update(const std::optional<Status>& status) {
    online_ = status.has_value();
    const auto s = status.value_or(Status{});
    indicate(*daemon_, online_ ? "Daemon online" : "Daemon offline", online_ ? green : amber);
    const bool live = s.output == "Live" && !s.privacy;
    std::string state = s.privacy ? "Privacy enabled" : s.camera;
    if (state == "Absent") state = "Disconnected";
    if (state == "NetUp") state = "Connected";
    if (state == "WaitIdr") state = "Waiting for video";
    if (!online_) state = "Unavailable";
    indicate(*camera_, state, live ? green : state == "Ready" ? accent : amber);
    model_->accessibleName = s.model.empty() ? "GoPro HERO13 Black" : s.model;
    if (s.model.starts_with("HERO")) model_->accessibleName = "GoPro " + s.model;
    details_->accessibleName = online_ ? description(s) : "Start the daemon to control your camera.";
    closed_ = s.privacy;
    shutterState_->accessibleName = !online_ ? "Shutter unavailable" : closed_ ? "Privacy enabled" : "Privacy off";
    shutter_->accessibleName = closed_ ? "Open shutter" : "Close shutter";
    shutter_->setLoading(false);
    shutter_->states.enabled = controls_->states.enabled = stop_->states.enabled = online_;
    for (auto& item : adjustments_) item.slider->states.enabled = online_;
    restart_->accessibleName = online_ ? "Restart daemon" : "Start daemon";
    restart_->states.enabled = true;
    stop_->setLoading(false);
    restart_->setLoading(false);
    fps_->accessibleName = live ? decimal(s.fps) + " fps" : "—";
    bitrate_->accessibleName = live ? decimal(s.bitrate) + " Mbps" : "—";
    latency_->accessibleName = live ? decimal(s.latency) + " ms" : "—";
    backend_->accessibleName = online_ ? pipeline(s) : "—";
    pipewire_->accessibleName = online_ ? std::to_string(s.pipewire) : "—";
    obs_->accessibleName = online_ ? std::to_string(s.obs) : "—";
    v4l2_->accessibleName = online_ ? std::to_string(s.v4l2) : "—";
    const auto output = s.camera == "Ready" && s.output == "Disconnected" ? "Idle" : s.output;
    summary_->accessibleName = online_ ? "Camera  " + s.camera + "     /     Output  " + output
                                      : "No response from framelined";
    if (online_) syncSettings(s);
    requestFrame();
}

std::unique_ptr<ModalDialog> messageDialog(std::string title, std::string text) {
    auto dialog = std::make_unique<ModalDialog>(std::move(title));
    dialog->semanticId = "report";
    dialog->preferred = {690, 460};
    auto& content = dialog->body.emplace<TextEdit>(std::move(text));
    content.semanticId = "report/text";
    content.accessibleName = "Report";
    content.readOnly = content.wordWrap = content.sensitiveData = true;
    content.select(0, 0);
    content.flexGrow = 1;
    auto& done = dialog->buttonBar.emplace<Button>("Done", ButtonVariant::Primary);
    done.semanticId = "report/done";
    done.keep(done.clicked.connect(WeakRef<ModalDialog>(*dialog), &ModalDialog::accept));
    return dialog;
}

void Panel::report(UiContext& context, std::string title, std::string text) {
    push(messageDialog(std::move(title), std::move(text)), context);
    requestFrame();
}

void Panel::setDiagnosing(bool active) {
    diagnostics_->setLoading(active);
    requestFrame();
}

} // namespace frameline
