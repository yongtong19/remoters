import AppKit
import SwiftUI

public struct CliLaunchOptions: Equatable, Sendable {
    public var uiFixture: String?
    public var theme: ThemePreference?
    public var locale: AppLocale?
    public var screenshotOut: String?
    public var windowWidth: CGFloat = 1180
    public var windowHeight: CGFloat = 760

    public static func parse(_ args: [String]) -> CliLaunchOptions {
        var opts = CliLaunchOptions()
        var idx = 1
        while idx < args.count {
            let arg = args[idx]
            func nextVal() -> String? {
                guard idx + 1 < args.count else { return nil }
                idx += 1
                return args[idx]
            }
            if arg == "--ui-fixture" || arg == "--fixture" {
                opts.uiFixture = nextVal()
            } else if arg.hasPrefix("--ui-fixture=") {
                opts.uiFixture = String(arg.dropFirst("--ui-fixture=".count))
            } else if arg.hasPrefix("--fixture=") {
                opts.uiFixture = String(arg.dropFirst("--fixture=".count))
            } else if arg == "--theme" {
                if let v = nextVal() { opts.theme = ThemePreference(rawValue: v.lowercased()) }
            } else if arg.hasPrefix("--theme=") {
                let v = String(arg.dropFirst("--theme=".count)).lowercased()
                opts.theme = ThemePreference(rawValue: v)
            } else if arg == "--lang" {
                if let v = nextVal() { opts.locale = AppLocale.parse(v) }
            } else if arg.hasPrefix("--lang=") {
                opts.locale = AppLocale.parse(String(arg.dropFirst("--lang=".count)))
            } else if arg == "--screenshot-out" {
                opts.screenshotOut = nextVal()
            } else if arg.hasPrefix("--screenshot-out=") {
                opts.screenshotOut = String(arg.dropFirst("--screenshot-out=".count))
            }
            idx += 1
        }
        return opts
    }
}

@MainActor
final class RemotersMainWindow: NSWindow {
    func positionTrafficLights(centerFromTop: CGFloat = 18.0, leadingInset: CGFloat = 14.0) {
        guard !styleMask.contains(.fullScreen) else { return }
        guard let closeBtn = standardWindowButton(.closeButton),
              let minBtn = standardWindowButton(.miniaturizeButton),
              let zoomBtn = standardWindowButton(.zoomButton),
              let container = closeBtn.superview else {
            return
        }

        var closeFrame = closeBtn.frame
        var minFrame = minBtn.frame
        var zoomFrame = zoomBtn.frame

        let rawDx = minFrame.origin.x - closeFrame.origin.x
        let spacing = rawDx > 0 ? rawDx : 20.0
        let btnHeight = closeFrame.size.height > 0 ? closeFrame.size.height : 12.0
        let targetY = container.isFlipped
            ? (centerFromTop - btnHeight * 0.5)
            : (container.bounds.height - centerFromTop - btnHeight * 0.5)

        closeFrame.origin = NSPoint(x: leadingInset, y: targetY)
        minFrame.origin = NSPoint(x: leadingInset + spacing, y: targetY)
        zoomFrame.origin = NSPoint(x: leadingInset + spacing * 2.0, y: targetY)

        closeBtn.setFrameOrigin(closeFrame.origin)
        minBtn.setFrameOrigin(minFrame.origin)
        zoomBtn.setFrameOrigin(zoomFrame.origin)
    }

    override func layoutIfNeeded() {
        super.layoutIfNeeded()
        positionTrafficLights()
    }
}

@MainActor
final class RemotersAppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    private var mainWindow: RemotersMainWindow?
    private var statusItem: NSStatusItem?
    private var lastTraySharing: Bool = false
    private let store: AppStore
    private let launchOptions: CliLaunchOptions

    init(store: AppStore, launchOptions: CliLaunchOptions) {
        self.store = store
        self.launchOptions = launchOptions
        super.init()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.regular)

        if let scene = launchOptions.uiFixture {
            store.applyFixture(scene: scene)
        } else {
            store.bootstrapLiveEngine()
        }
        if let theme = launchOptions.theme {
            store.setTheme(theme)
        }
        if let locale = launchOptions.locale {
            store.setLocale(locale)
        }

        if launchOptions.screenshotOut == nil {
            setupMainMenu()
        }
        setupMainWindow()
        setupStatusBarItem()
        NSApp.activate(ignoringOtherApps: true)

        if let outPath = launchOptions.screenshotOut, !outPath.isEmpty {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.65) { [weak self] in
                self?.captureMainWindowPNG(to: outPath)
                NSApp.terminate(nil)
            }
        }
    }

    static func shouldTerminateAfterLastWindowClosed(
        isFixtureMode: Bool,
        isSharing: Bool,
        hasActiveLiveCoherence: Bool
    ) -> Bool {
        if isFixtureMode {
            return true
        }
        return !isSharing && !hasActiveLiveCoherence
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        // Keep running in menu bar when hosting/background service is active or when
        // live Coherence Mode intentionally hides the main window; exit cleanly in fixture mode.
        Self.shouldTerminateAfterLastWindowClosed(
            isFixtureMode: launchOptions.uiFixture != nil,
            isSharing: store.share.isSharing,
            hasActiveLiveCoherence: store.hasActiveLiveCoherence
        )
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if !flag && !store.hasActiveLiveCoherence {
            mainWindow?.makeKeyAndOrderFront(nil)
        }
        return true
    }

    func applicationWillTerminate(_ notification: Notification) {
        store.stopLiveTimers()
        store.bridge.shutdown()
    }

    private func setupMainWindow() {
        let contentRect = NSRect(
            x: 0,
            y: 0,
            width: launchOptions.windowWidth,
            height: launchOptions.windowHeight
        )
        let window = RemotersMainWindow(
            contentRect: contentRect,
            styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        window.delegate = self
        window.title = "Remote.rs"
        window.titleVisibility = .hidden
        window.titlebarAppearsTransparent = true
        window.titlebarSeparatorStyle = .none
        window.isMovableByWindowBackground = false
        window.collectionBehavior.insert(.fullScreenPrimary)
        window.minSize = NSSize(width: 860, height: 560)
        window.appearance = store.themePreference.nsAppearance
        window.center()

        store.onToggleFullScreen = { [weak window] in
            window?.toggleFullScreen(nil)
        }
        store.onHostSharingChanged = { [weak self] sharing in
            self?.updateStatusBarIcon(sharing: sharing)
        }

        let hosting = NSHostingController(rootView: MainWindowView(store: store))
        hosting.sizingOptions = []
        hosting.safeAreaRegions = []
        window.contentViewController = hosting
        window.setContentSize(NSSize(width: launchOptions.windowWidth, height: launchOptions.windowHeight))
        window.center()
        window.makeKeyAndOrderFront(nil)
        window.positionTrafficLights()
        self.mainWindow = window
    }

    func windowDidResize(_ notification: Notification) { mainWindow?.positionTrafficLights() }
    func windowDidEndLiveResize(_ notification: Notification) { mainWindow?.positionTrafficLights() }
    func windowWillEnterFullScreen(_ notification: Notification) {
        store.setFullScreen(true)
    }
    func windowDidEnterFullScreen(_ notification: Notification) {
        store.setFullScreen(true)
    }
    func windowWillExitFullScreen(_ notification: Notification) {
        store.setFullScreen(false)
    }
    func windowDidExitFullScreen(_ notification: Notification) {
        store.setFullScreen(false)
        mainWindow?.positionTrafficLights()
        DispatchQueue.main.async { [weak self] in
            self?.mainWindow?.positionTrafficLights()
        }
    }
    func windowDidBecomeKey(_ notification: Notification) { mainWindow?.positionTrafficLights() }
    func windowDidResignKey(_ notification: Notification) { mainWindow?.positionTrafficLights() }

    private func setupMainMenu() {
        let mainMenu = NSMenu()

        // Application menu (Cmd+Q / Cmd+H)
        let appItem = NSMenuItem()
        mainMenu.addItem(appItem)
        let appMenu = NSMenu()
        appMenu.addItem(withTitle: "Hide Remote.rs", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        let hideOthersItem = NSMenuItem(
            title: "Hide Others",
            action: #selector(NSApplication.hideOtherApplications(_:)),
            keyEquivalent: "h"
        )
        hideOthersItem.keyEquivalentModifierMask = [.command, .option]
        appMenu.addItem(hideOthersItem)
        appMenu.addItem(withTitle: "Show All", action: #selector(NSApplication.unhideAllApplications(_:)), keyEquivalent: "")
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Quit Remote.rs", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appItem.submenu = appMenu

        // Edit menu (Undo/Redo/Cut/Copy/Paste/Select All for local TextFields)
        let editItem = NSMenuItem()
        mainMenu.addItem(editItem)
        let editMenu = NSMenu(title: "Edit")
        editMenu.addItem(withTitle: "Undo", action: Selector(("undo:")), keyEquivalent: "z")
        let redoItem = NSMenuItem(title: "Redo", action: Selector(("redo:")), keyEquivalent: "z")
        redoItem.keyEquivalentModifierMask = [.command, .shift]
        editMenu.addItem(redoItem)
        editMenu.addItem(.separator())
        editMenu.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        editMenu.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        editMenu.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenu.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editItem.submenu = editMenu

        // View menu (Cmd+Ctrl+F native macOS fullscreen toggle)
        let viewItem = NSMenuItem()
        mainMenu.addItem(viewItem)
        let viewMenu = NSMenu(title: "View")
        let fullScreenItem = NSMenuItem(
            title: "Enter Full Screen",
            action: #selector(NSWindow.toggleFullScreen(_:)),
            keyEquivalent: "f"
        )
        fullScreenItem.keyEquivalentModifierMask = [.command, .control]
        viewMenu.addItem(fullScreenItem)
        viewItem.submenu = viewMenu

        // Window menu (Cmd+M / Cmd+W)
        let windowItem = NSMenuItem()
        mainMenu.addItem(windowItem)
        let windowMenu = NSMenu(title: "Window")
        windowMenu.addItem(withTitle: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        windowMenu.addItem(withTitle: "Close", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        windowItem.submenu = windowMenu

        NSApp.mainMenu = mainMenu
        NSApp.windowsMenu = windowMenu
    }

    private func setupStatusBarItem() {
        guard launchOptions.screenshotOut == nil else { return }
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        lastTraySharing = store.share.isSharing
        if let button = item.button {
            button.image = RemotersBrandIcon.makeTrayTemplateImage(sharing: lastTraySharing)
            button.imagePosition = .imageOnly
            button.toolTip = "Remote.rs"
        }
        let menu = NSMenu()
        let openItem = NSMenuItem(title: "Open Remote.rs", action: #selector(handleOpenWindow), keyEquivalent: "")
        openItem.target = self
        menu.addItem(openItem)
        menu.addItem(.separator())
        let quitItem = NSMenuItem(title: "Quit Remote.rs", action: #selector(handleQuit), keyEquivalent: "q")
        quitItem.target = self
        menu.addItem(quitItem)
        item.menu = menu
        self.statusItem = item
    }

    private func updateStatusBarIcon(sharing: Bool) {
        guard sharing != lastTraySharing, let button = statusItem?.button else { return }
        lastTraySharing = sharing
        button.image = RemotersBrandIcon.makeTrayTemplateImage(sharing: sharing)
    }

    @objc private func handleOpenWindow() {
        mainWindow?.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    @objc private func handleQuit() {
        NSApp.terminate(nil)
    }

    /// Captures the full live `NSWindow` content (including traffic lights & native AppKit surfaces)
    /// into a deterministic Retina PNG for visual verification.
    private func captureMainWindowPNG(to path: String) {
        guard let window = mainWindow, let frameView = window.contentView?.superview else { return }
        window.displayIfNeeded()
        frameView.layoutSubtreeIfNeeded()
        window.positionTrafficLights()
        let bounds = frameView.bounds
        guard let rep = frameView.bitmapImageRepForCachingDisplay(in: bounds) else { return }
        frameView.cacheDisplay(in: bounds, to: rep)
        guard let png = rep.representation(using: .png, properties: [:]) else { return }
        let url = URL(fileURLWithPath: path)
        try? FileManager.default.createDirectory(
            at: url.deletingLastPathComponent(),
            withIntermediateDirectories: true
        )
        try? png.write(to: url)
    }
}

@main
struct RemotersAppMain {
    static func main() {
        let args = CommandLine.arguments
        // 1. Handle non-GUI helper/daemon/service modes BEFORE booting AppKit.
        if let exitCode = EngineBridge.tryRunCliMode(arguments: args) {
            exit(exitCode)
        }

        // 2. Boot native AppKit + SwiftUI shell on MainActor.
        let options = CliLaunchOptions.parse(args)
        MainActor.assumeIsolated {
            let app = NSApplication.shared
            let store = AppStore()
            let delegate = RemotersAppDelegate(store: store, launchOptions: options)
            app.delegate = delegate
            withExtendedLifetime(delegate) {
                app.run()
            }
        }
    }
}
