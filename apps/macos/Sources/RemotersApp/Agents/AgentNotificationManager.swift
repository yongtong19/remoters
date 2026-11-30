import AppKit
import Foundation
import UserNotifications

/// Formatted notification payload produced by `AgentNotificationManager` for `.blocked` / `.done` events.
public struct AgentNotificationContent: Equatable, Hashable, Sendable {
    public let identifier: String
    public let title: String
    public let subtitle: String
    public let body: String
    public let machineId: String
    public let terminalAddress: String
    public let workState: AgentWorkState

    public init(
        identifier: String,
        title: String,
        subtitle: String,
        body: String,
        machineId: String,
        terminalAddress: String,
        workState: AgentWorkState
    ) {
        self.identifier = identifier
        self.title = title
        self.subtitle = subtitle
        self.body = body
        self.machineId = machineId
        self.terminalAddress = terminalAddress
        self.workState = workState
    }

    public var userInfo: [String: String] {
        [
            AgentNotificationManager.userInfoMachineIdKey: machineId,
            AgentNotificationManager.userInfoTerminalAddressKey: terminalAddress,
            AgentNotificationManager.userInfoStateKey: workState.rawValue,
        ]
    }
}

/// Native macOS `UNUserNotificationCenter` helper for coding agent `blocked` / `done` transitions.
///
/// Gracefully guards every `UNUserNotificationCenter.current()` access when running in unsigned,
/// test (`swift test`), or unbundled CLI contexts where `Bundle.main.bundleIdentifier` is `nil`
/// or the process is not running from a `.app` bundle.
@MainActor
public final class AgentNotificationManager: NSObject {
    public static let shared = AgentNotificationManager()

    public nonisolated static let userInfoMachineIdKey = "remoters.agent.machine_id"
    public nonisolated static let userInfoTerminalAddressKey = "remoters.agent.terminal_address"
    public nonisolated static let userInfoStateKey = "remoters.agent.state"

    /// Callback invoked on the main actor when the user clicks a delivered agent notification.
    public var onFocusTerminal: (@MainActor (_ machineId: String, _ terminalAddress: String) -> Void)?

    /// Whether to display notification banners even while Remote.rs is the frontmost active app.
    public var presentWhenFrontmost: Bool = true

    /// Controls EN / zh-CN copy for notification headers and fallback body text.
    public var isChinese: Bool = false

    /// Test hook allowing unit tests to suppress system UNUserNotificationCenter delivery even inside an app host.
    public var suppressSystemDelivery: Bool = false

    /// Recent delivered notifications (capped at 64 entries) for diagnostics and unit testing.
    public private(set) var deliveredHistory: [AgentNotificationContent] = []

    private var delegateInstalled = false
    private var authorizationRequested = false

    /// Returns `true` only when running inside a proper `.app` bundle with a non-empty bundle identifier.
    /// Calling `UNUserNotificationCenter.current()` outside an `.app` bundle throws an Obj-C exception.
    public static var isSystemNotificationCenterAvailable: Bool {
        guard let bundleId = Bundle.main.bundleIdentifier, !bundleId.isEmpty else {
            return false
        }
        return Bundle.main.bundleURL.pathExtension.lowercased() == "app"
    }

    public override init() {
        super.init()
    }

    /// Attaches `self` as the `UNUserNotificationCenter` delegate when running inside a valid `.app` bundle.
    public func configureSystemDelegateIfAvailable() {
        guard Self.isSystemNotificationCenterAvailable, !suppressSystemDelivery, !delegateInstalled else {
            return
        }
        delegateInstalled = true
        UNUserNotificationCenter.current().delegate = self
    }

    /// Requests macOS notification authorization (`alert`, `sound`, `badge`) once when running in a valid `.app` bundle.
    public func requestAuthorizationIfNeeded() {
        guard Self.isSystemNotificationCenterAvailable, !suppressSystemDelivery, !authorizationRequested else {
            return
        }
        authorizationRequested = true
        configureSystemDelegateIfAvailable()
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge]) { _, _ in
            // Authorization state is checked lazily by macOS when notifications are posted.
        }
    }

    /// Formats a notification payload ONLY for `.blocked` and `.done` states; returns `nil` for other states.
    public static func buildContent(
        for notification: AgentNotificationDTO,
        isChinese: Bool = false
    ) -> AgentNotificationContent? {
        let state = notification.workState
        guard state == .blocked || state == .done else {
            return nil
        }

        let badgeTitle: String
        let fallbackBody: String
        switch state {
        case .blocked:
            badgeTitle = isChinese
                ? "等待确认 · \(notification.displayName)"
                : "Needs Attention · \(notification.displayName)"
            if let kind = notification.kind?.trimmingCharacters(in: .whitespacesAndNewlines), !kind.isEmpty {
                fallbackBody = isChinese
                    ? "智能体在等待输入（\(kind)）"
                    : "Agent is waiting for input (\(kind))."
            } else {
                fallbackBody = isChinese
                    ? "智能体需要你的确认才能继续。"
                    : "Agent needs your approval to continue."
            }
        case .done:
            badgeTitle = isChinese
                ? "任务完成 · \(notification.displayName)"
                : "Agent Done · \(notification.displayName)"
            fallbackBody = isChinese
                ? "当前任务已完成，点击查看输出。"
                : "Task completed. Click to view terminal output."
        default:
            return nil
        }

        let trimmedMsg = notification.msg?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let body = trimmedMsg.isEmpty ? fallbackBody : trimmedMsg
        let subtitle = notification.terminalTitle.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? notification.terminalAddress
            : notification.terminalTitle

        let identifier = "remoters.agent.\(notification.machineId).\(notification.terminalAddress).\(state.rawValue).\(UUID().uuidString)"

        return AgentNotificationContent(
            identifier: identifier,
            title: badgeTitle,
            subtitle: subtitle,
            body: body,
            machineId: notification.machineId,
            terminalAddress: notification.terminalAddress,
            workState: state
        )
    }

    /// Posts a macOS notification for a `.blocked` or `.done` agent transition.
    /// Safe to invoke in headless / `swift test` environments (records to `deliveredHistory` without calling `UNUserNotificationCenter`).
    @discardableResult
    public func post(_ notification: AgentNotificationDTO) -> AgentNotificationContent? {
        guard let built = Self.buildContent(for: notification, isChinese: isChinese) else {
            return nil
        }

        deliveredHistory.append(built)
        if deliveredHistory.count > 64 {
            deliveredHistory.removeFirst(deliveredHistory.count - 64)
        }

        guard Self.isSystemNotificationCenterAvailable, !suppressSystemDelivery else {
            return built
        }

        configureSystemDelegateIfAvailable()

        let content = UNMutableNotificationContent()
        content.title = built.title
        content.subtitle = built.subtitle
        content.body = built.body
        content.sound = .default
        content.userInfo = built.userInfo
        if #available(macOS 12.0, *) {
            content.interruptionLevel = built.workState == .blocked ? .timeSensitive : .active
        }

        let request = UNNotificationRequest(
            identifier: built.identifier,
            content: content,
            trigger: nil
        )
        UNUserNotificationCenter.current().add(request) { _ in }
        return built
    }

    /// Routes a clicked notification's `userInfo` to `onFocusTerminal(machineId, terminalAddress)`.
    @discardableResult
    public func handleNotificationResponse(userInfo: [AnyHashable: Any]) -> Bool {
        guard let machineId = userInfo[Self.userInfoMachineIdKey] as? String,
              let terminalAddress = userInfo[Self.userInfoTerminalAddressKey] as? String,
              !machineId.isEmpty,
              !terminalAddress.isEmpty else {
            return false
        }

        if Self.isSystemNotificationCenterAvailable && !suppressSystemDelivery {
            NSApp?.activate(ignoringOtherApps: true)
        }
        onFocusTerminal?(machineId, terminalAddress)
        return true
    }

    /// Clears recorded delivery history (useful for test isolation).
    public func clearHistory() {
        deliveredHistory.removeAll()
    }
}

extension AgentNotificationManager: UNUserNotificationCenterDelegate {
    nonisolated public func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        let handler = SendableCompletionHandler(completionHandler)
        Task { @MainActor in
            if self.presentWhenFrontmost {
                handler.call([.banner, .list, .sound])
            } else {
                handler.call([])
            }
        }
    }

    nonisolated public func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        let machineId = response.notification.request.content.userInfo[AgentNotificationManager.userInfoMachineIdKey] as? String
        let terminalAddress = response.notification.request.content.userInfo[AgentNotificationManager.userInfoTerminalAddressKey] as? String
        let handler = SendableVoidHandler(completionHandler)
        Task { @MainActor in
            if let machineId, let terminalAddress {
                _ = self.handleNotificationResponse(userInfo: [
                    AgentNotificationManager.userInfoMachineIdKey: machineId,
                    AgentNotificationManager.userInfoTerminalAddressKey: terminalAddress,
                ])
            }
            handler.call()
        }
    }
}

private struct SendableCompletionHandler: @unchecked Sendable {
    let block: (UNNotificationPresentationOptions) -> Void
    init(_ block: @escaping (UNNotificationPresentationOptions) -> Void) {
        self.block = block
    }
    func call(_ options: UNNotificationPresentationOptions) {
        block(options)
    }
}

private struct SendableVoidHandler: @unchecked Sendable {
    let block: () -> Void
    init(_ block: @escaping () -> Void) {
        self.block = block
    }
    func call() {
        block()
    }
}
