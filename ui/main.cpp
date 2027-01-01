#include "panel.h"

#include <nuski/app/application.h>
#include <nuski/core/thread_pool.h>

#include <cstdlib>
#include <iostream>
#include <iterator>

namespace frameline {
namespace {
using namespace nuski;
using namespace nuski::ui;

int showDialog(std::string title, bool question) {
    std::string body(std::istreambuf_iterator<char>(std::cin), {});
    int result = question ? 1 : 0;
    app::Application app;
    auto config = app::defaultWindowConfig();
    config.appId = "frameline";
    config.title = title;
    config.width = 580;
    config.height = question ? 220 : 380;
    config.minWidth = 390;
    config.minHeight = 200;

    std::unique_ptr<ModalDialog> dialog;
    if (question) {
        dialog = std::make_unique<ConfirmDialog>(title, body, "Enable", ConfirmationKind::Destructive);
        dialog->semanticId = "installer/confirm";
        static_cast<Label&>(*dialog->body.children().front()).wordWrap = true;
    } else {
        dialog = messageDialog(title, body);
    }
    auto& view = *dialog;
    auto handle = app.createWindow(std::move(dialog), config);
    auto* session = app.session(handle);
    if (!session) {
        std::cerr << app.lastError() << '\n';
        return 2;
    }
    style(session->context());
    view.keep(view.finished.connect([&](bool ok) {
        result = question && !ok ? 1 : 0;
        app.loop().post([&] { app.close(handle); });
    }));
    app.run();
    return result;
}

class Desktop {
public:
    explicit Desktop(Path bin) : bin_(std::move(bin)) {}

    int run() {
        auto config = app::defaultWindowConfig();
        config.title = "Frameline";
        config.appId = "frameline";
        config.width = 920;
        config.height = 714;
        config.minWidth = 480;
        config.minHeight = 380;
        config.visible = false;
        auto root = std::make_unique<Panel>([this](Args args) { dispatch(std::move(args)); });
        panel_ = WeakRef<Panel>(*root);
        handle_ = app_.createWindow(std::move(root), config);
        auto* session = app_.session(handle_);
        if (!session) {
            std::cerr << "Frameline: " << app_.lastError() << '\n';
            return 1;
        }
        style(session->context());
        session->onClosing = [this] { panel_.invoke(&Panel::flushEdits); };
        dispatch({"--start"});
        app_.loop().addTimer(1000, true, [this] { if (!pending_) refresh(); });
        session->show();
        app_.run();
        return 0;
    }

private:
    Path bin_;
    SerialLane commands_;
    ThreadPool tools_{1};
    WeakRef<Panel> panel_;
    window::WindowHandle handle_;
    unsigned pending_{};
    app::Application app_;

    // A read queued before a setting change cannot overwrite the user's input.
    // Serialize CLI writes because each grade update merges with the last grade.
    void refresh() {
        ++pending_;
        (void)commands_.submitTo(app_.loop(), panel_, readStatus,
            [this](Panel& panel, std::optional<Status> status) {
                if (--pending_ == 0) panel.update(status);
            });
    }

    void dispatch(Args args) {
        const auto action = args.front();
        if (action == "doctor") return diagnose();
        if (action == "--enable-system") {
            std::string error;
            if (!core::Process::spawnDetached(bin_ / "frameline-service", args, {}, &error))
                report("Setup unavailable", error);
            return;
        }
        if (action.starts_with("--")) panel_.invoke([&](Panel& p) { p.busy(action); });
        ++pending_;
        (void)commands_.submitTo(app_.loop(), panel_,
            [bin = bin_, args = std::move(args)] { return execute(bin, args); },
            [this, action](Panel&, Result result) {
                --pending_;
                if (action == "--stop" && result.ok) {
                    app_.close(handle_);
                    return;
                }
                if (!result.ok) report("Frameline command failed", std::move(result.text));
                if (!pending_) refresh();
            });
    }

    void report(std::string title, std::string text) {
        // A startup error may arrive before the first paint binds the widget tree.
        if (auto* session = app_.session(handle_)) {
            panel_.invoke([&](Panel& panel) {
                panel.report(session->context(), std::move(title), std::move(text));
            });
        }
    }

    void diagnose() {
        panel_.invoke([](Panel& p) { p.setDiagnosing(true); });
        (void)tools_.submitTo(app_.loop(), panel_, [bin = bin_] { return diagnostics(bin); },
            [this](Panel& panel, std::string text) {
                panel.setDiagnosing(false);
                report("Camera status and diagnostics", std::move(text));
            });
    }
};

bool hasDisplay() {
    auto x11 = std::getenv("DISPLAY");
    auto wayland = std::getenv("WAYLAND_DISPLAY");
    return (x11 && *x11) || (wayland && *wayland);
}

int launch(const Path& bin, const Args& args) {
    if (args.size() == 2 && (args[0] == "--message" || args[0] == "--confirm"))
        return showDialog(args[1], args[0] == "--confirm");
    if (args.empty() && hasDisplay()) return Desktop(bin).run();

    auto option = args.empty() ? "--status" : args[0];
    if (args.size() > 1 || (option != "--privacy-on" && option != "--privacy-off" &&
        option != "--enable-system" && option != "--restart" && option != "--stop" && option != "--status")) {
        std::cout << "Usage: frameline-ui [--privacy-on|--privacy-off|--enable-system|--restart|--stop|--status]\n";
        return option == "--help" || option == "-h" ? 0 : 2;
    }
    std::string error;
    auto code = core::Process::run(bin / "frameline-service", {option}, {}, &error);
    if (!code) std::cerr << "frameline-service: " << error << '\n';
    return code.value_or(1);
}
} // namespace
} // namespace frameline

int main(int argc, char** argv) {
    try {
        auto bin = std::filesystem::canonical("/proc/self/exe").parent_path();
        return frameline::launch(bin, {argv + 1, argv + argc});
    } catch (const std::exception& error) {
        std::cerr << "Frameline: " << error.what() << '\n';
        return 1;
    }
}
