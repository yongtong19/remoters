import Foundation

// MARK: - Work State & Severity Ordering

/// Normalized lifecycle/work state for an agent terminal, used for status badges and severity sorting.
public enum AgentWorkState: String, Codable, Equatable, Hashable, CaseIterable, Sendable {
    case blocked
    case error
    case working
    case done
    case idle
    case finished

    /// Lower numeric value sorts higher in attention priority:
    /// `blocked` > `error` > `working` > `done` > `idle` > `finished`.
    public var sortRank: Int {
        switch self {
        case .blocked: return 0
        case .error: return 1
        case .working: return 2
        case .done: return 3
        case .idle: return 4
        case .finished: return 5
        }
    }

    public var needsAttention: Bool {
        self == .blocked || self == .error
    }

    public init(rawStatus: String) {
        switch rawStatus.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "blocked", "waiting", "approval":
            self = .blocked
        case "error", "failed":
            self = .error
        case "working", "running", "busy":
            self = .working
        case "done", "completed", "success":
            self = .done
        case "finished", "exited":
            self = .finished
        default:
            self = .idle
        }
    }

    public func label(isChinese: Bool) -> String {
        if isChinese {
            switch self {
            case .blocked: return "需确认"
            case .error: return "异常"
            case .working: return "运行中"
            case .done: return "已完成"
            case .idle: return "空闲"
            case .finished: return "已结束"
            }
        }
        switch self {
        case .blocked: return "Blocked"
        case .error: return "Error"
        case .working: return "Working"
        case .done: return "Done"
        case .idle: return "Idle"
        case .finished: return "Finished"
        }
    }
}

// MARK: - Rust `herdr` Engine DTOs

/// Matches Rust `herdr::protocol::HerdrStatus`.
public struct AgentStatusDTO: Codable, Equatable, Hashable, Sendable {
    public var state: String
    public var kind: String?
    public var msg: String?
    public var title: String?
    public var app: String?
    public var progress: Int?

    public enum CodingKeys: String, CodingKey {
        case state
        case kind
        case msg
        case title
        case app
        case progress
    }

    public init(
        state: String,
        kind: String? = nil,
        msg: String? = nil,
        title: String? = nil,
        app: String? = nil,
        progress: Int? = nil
    ) {
        self.state = state
        self.kind = kind
        self.msg = msg
        self.title = title
        self.app = app
        self.progress = progress
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.state = try c.decodeIfPresent(String.self, forKey: .state) ?? "idle"
        self.kind = try c.decodeIfPresent(String.self, forKey: .kind)
        self.msg = try c.decodeIfPresent(String.self, forKey: .msg)
        self.title = try c.decodeIfPresent(String.self, forKey: .title)
        self.app = try c.decodeIfPresent(String.self, forKey: .app)
        self.progress = try c.decodeIfPresent(Int.self, forKey: .progress)
    }

    public var workState: AgentWorkState {
        AgentWorkState(rawStatus: state)
    }
}

/// Matches Rust `herdr::protocol::HerdrForeground`.
public struct AgentForegroundDTO: Codable, Equatable, Hashable, Sendable {
    public var pid: Int
    public var name: String
    public var argv: [String]
    public var cwd: String

    public enum CodingKeys: String, CodingKey {
        case pid
        case name
        case argv
        case cwd
    }

    public init(
        pid: Int = 0,
        name: String = "",
        argv: [String] = [],
        cwd: String = ""
    ) {
        self.pid = pid
        self.name = name
        self.argv = argv
        self.cwd = cwd
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.pid = try c.decodeIfPresent(Int.self, forKey: .pid) ?? 0
        self.name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
        self.argv = try c.decodeIfPresent([String].self, forKey: .argv) ?? []
        self.cwd = try c.decodeIfPresent(String.self, forKey: .cwd) ?? ""
    }
}

/// Matches Rust `herdr::protocol::HerdrTerminal`.
public struct AgentTerminalDTO: Identifiable, Codable, Equatable, Hashable, Sendable {
    public var id: String { address }

    public var address: String
    public var name: String?
    public var argv: [String]
    public var cwd: String
    public var state: String
    public var status: AgentStatusDTO?
    public var statusMs: UInt64?
    public var title: String
    public var cols: Int
    public var rows: Int
    public var createdMs: UInt64
    public var finishedMs: UInt64?
    public var exitCode: Int?
    public var template: String?
    public var labels: [String: String]
    public var foreground: AgentForegroundDTO?
    public var pid: Int?
    public var keep: Bool
    public var reason: String?
    public var turn: UInt64

    public enum CodingKeys: String, CodingKey {
        case address
        case name
        case argv
        case cwd
        case state
        case status
        case statusMs = "status_ms"
        case title
        case cols
        case rows
        case createdMs = "created_ms"
        case finishedMs = "finished_ms"
        case exitCode = "exit_code"
        case template
        case labels
        case foreground
        case pid
        case keep
        case reason
        case turn
    }

    public init(
        address: String,
        name: String? = nil,
        argv: [String] = [],
        cwd: String = "",
        state: String = "live",
        status: AgentStatusDTO? = nil,
        statusMs: UInt64? = nil,
        title: String = "",
        cols: Int = 120,
        rows: Int = 36,
        createdMs: UInt64 = 0,
        finishedMs: UInt64? = nil,
        exitCode: Int? = nil,
        template: String? = nil,
        labels: [String: String] = [:],
        foreground: AgentForegroundDTO? = nil,
        pid: Int? = nil,
        keep: Bool = false,
        reason: String? = nil,
        turn: UInt64 = 0
    ) {
        self.address = address
        self.name = name
        self.argv = argv
        self.cwd = cwd
        self.state = state
        self.status = status
        self.statusMs = statusMs
        self.title = title
        self.cols = cols
        self.rows = rows
        self.createdMs = createdMs
        self.finishedMs = finishedMs
        self.exitCode = exitCode
        self.template = template
        self.labels = labels
        self.foreground = foreground
        self.pid = pid
        self.keep = keep
        self.reason = reason
        self.turn = turn
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.address = try c.decode(String.self, forKey: .address)
        self.name = try c.decodeIfPresent(String.self, forKey: .name)
        self.argv = try c.decodeIfPresent([String].self, forKey: .argv) ?? []
        self.cwd = try c.decodeIfPresent(String.self, forKey: .cwd) ?? ""
        self.state = try c.decodeIfPresent(String.self, forKey: .state) ?? "live"
        self.status = try c.decodeIfPresent(AgentStatusDTO.self, forKey: .status)
        self.statusMs = try c.decodeIfPresent(UInt64.self, forKey: .statusMs)
        self.title = try c.decodeIfPresent(String.self, forKey: .title) ?? ""
        self.cols = try c.decodeIfPresent(Int.self, forKey: .cols) ?? 80
        self.rows = try c.decodeIfPresent(Int.self, forKey: .rows) ?? 24
        self.createdMs = try c.decodeIfPresent(UInt64.self, forKey: .createdMs) ?? 0
        self.finishedMs = try c.decodeIfPresent(UInt64.self, forKey: .finishedMs)
        self.exitCode = try c.decodeIfPresent(Int.self, forKey: .exitCode)
        self.template = try c.decodeIfPresent(String.self, forKey: .template)
        self.labels = try c.decodeIfPresent([String: String].self, forKey: .labels) ?? [:]
        self.foreground = try c.decodeIfPresent(AgentForegroundDTO.self, forKey: .foreground)
        self.pid = try c.decodeIfPresent(Int.self, forKey: .pid)
        self.keep = try c.decodeIfPresent(Bool.self, forKey: .keep) ?? false
        self.reason = try c.decodeIfPresent(String.self, forKey: .reason)
        self.turn = try c.decodeIfPresent(UInt64.self, forKey: .turn) ?? 0
    }

    public var isLive: Bool {
        state.lowercased() == "live"
    }

    public var isFinished: Bool {
        state.lowercased() == "finished"
    }

    /// Resolved work state accounting for terminal lifecycle (`finished` overrides lingering status).
    public var effectiveWorkState: AgentWorkState {
        if isFinished {
            return .finished
        }
        return status?.workState ?? .idle
    }

    /// Severity rank for attention-first sorting (`blocked` < `error` < `working` < `done` < `idle` < `finished`).
    public var severityRank: Int {
        effectiveWorkState.sortRank
    }

    /// Human-friendly title matching `herdr::hub::term_display_title` with rich fallbacks.
    public var displayTitle: String {
        let trimmedTitle = title.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmedTitle.isEmpty {
            return trimmedTitle
        }
        if let statusTitle = status?.title?.trimmingCharacters(in: .whitespacesAndNewlines),
           !statusTitle.isEmpty {
            return statusTitle
        }
        if let trimmedName = name?.trimmingCharacters(in: .whitespacesAndNewlines),
           !trimmedName.isEmpty {
            return trimmedName
        }
        if let tmpl = template?.trimmingCharacters(in: .whitespacesAndNewlines),
           !tmpl.isEmpty {
            return tmpl
        }
        if let fgName = foreground?.name.trimmingCharacters(in: .whitespacesAndNewlines),
           !fgName.isEmpty {
            return fgName
        }
        return address
    }

    /// Shortened working directory replacing common home directory prefixes with `~`.
    public var shortCwd: String {
        let raw = (foreground?.cwd.isEmpty == false ? foreground?.cwd : nil) ?? cwd
        return Self.abbreviatePath(raw)
    }

    /// Compact secondary subtitle for sidebar rows (prioritizing status message, then foreground + cwd).
    public var subtitle: String {
        if !isFinished,
           let msg = status?.msg?.trimmingCharacters(in: .whitespacesAndNewlines),
           !msg.isEmpty {
            return msg
        }
        if isFinished {
            if let code = exitCode {
                return code == 0 ? "exited (0) · \(shortCwd)" : "exit \(code) · \(shortCwd)"
            }
            if let reason, !reason.isEmpty {
                return "\(reason) · \(shortCwd)"
            }
        }
        let fg = foreground?.name.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let path = shortCwd
        if !fg.isEmpty && !path.isEmpty {
            return "\(fg) · \(path)"
        }
        if !path.isEmpty {
            return path
        }
        if !fg.isEmpty {
            return fg
        }
        return address
    }

    public static func abbreviatePath(_ path: String) -> String {
        let trimmed = path.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "" }
        if trimmed.hasPrefix("/Users/") {
            let comps = trimmed.split(separator: "/", omittingEmptySubsequences: true)
            if comps.count >= 2 {
                let tail = comps.dropFirst(2).joined(separator: "/")
                return tail.isEmpty ? "~" : "~/\(tail)"
            }
        } else if trimmed.hasPrefix("/home/") {
            let comps = trimmed.split(separator: "/", omittingEmptySubsequences: true)
            if comps.count >= 2 {
                let tail = comps.dropFirst(2).joined(separator: "/")
                return tail.isEmpty ? "~" : "~/\(tail)"
            }
        } else if trimmed.lowercased().hasPrefix("c:\\users\\") {
            let comps = trimmed.split(separator: "\\", omittingEmptySubsequences: true)
            if comps.count >= 3 {
                let tail = comps.dropFirst(3).joined(separator: "\\")
                return tail.isEmpty ? "~" : "~\\\(tail)"
            }
        }
        return trimmed
    }

    /// Sorts terminals by severity (`blocked` > `error` > `working` > `done` > `idle` > `finished`),
    /// then by most recent status/creation timestamp, then address for stability.
    public static func sortedBySeverity(_ terminals: [AgentTerminalDTO]) -> [AgentTerminalDTO] {
        terminals.sorted { lhs, rhs in
            if lhs.severityRank != rhs.severityRank {
                return lhs.severityRank < rhs.severityRank
            }
            let lhsTs = lhs.statusMs ?? lhs.createdMs
            let rhsTs = rhs.statusMs ?? rhs.createdMs
            if lhsTs != rhsTs {
                return lhsTs > rhsTs
            }
            return lhs.address < rhs.address
        }
    }
}

/// Matches Rust `herdr::protocol::HerdrTemplate`.
public struct AgentTemplateDTO: Identifiable, Codable, Equatable, Hashable, Sendable {
    public var id: String { name }

    public var name: String
    public var description: String
    public var command: String
    public var error: String?

    public enum CodingKeys: String, CodingKey {
        case name
        case description
        case command
        case error
    }

    public init(
        name: String,
        description: String = "",
        command: String = "",
        error: String? = nil
    ) {
        self.name = name
        self.description = description
        self.command = command
        self.error = error
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.name = try c.decode(String.self, forKey: .name)
        self.description = try c.decodeIfPresent(String.self, forKey: .description) ?? ""
        self.command = try c.decodeIfPresent(String.self, forKey: .command) ?? ""
        self.error = try c.decodeIfPresent(String.self, forKey: .error)
    }
}

/// Matches Rust `herdr::protocol::AgentMachineSnapshot`.
public struct AgentMachineDTO: Identifiable, Codable, Equatable, Hashable, Sendable {
    public var id: String { machineId }

    public var machineId: String
    public var displayName: String
    public var isLocal: Bool
    public var connectionState: String
    public var hcVersion: String?
    public var error: String?
    public var terminals: [AgentTerminalDTO]
    public var templates: [AgentTemplateDTO]

    public enum CodingKeys: String, CodingKey {
        case machineId = "machine_id"
        case displayName = "display_name"
        case isLocal = "is_local"
        case connectionState = "connection_state"
        case hcVersion = "hc_version"
        case error
        case terminals
        case templates
    }

    public init(
        machineId: String,
        displayName: String,
        isLocal: Bool = false,
        connectionState: String = "connected",
        hcVersion: String? = nil,
        error: String? = nil,
        terminals: [AgentTerminalDTO] = [],
        templates: [AgentTemplateDTO] = []
    ) {
        self.machineId = machineId
        self.displayName = displayName
        self.isLocal = isLocal
        self.connectionState = connectionState
        self.hcVersion = hcVersion
        self.error = error
        self.terminals = terminals
        self.templates = templates
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.machineId = try c.decode(String.self, forKey: .machineId)
        self.displayName = try c.decodeIfPresent(String.self, forKey: .displayName) ?? machineId
        self.isLocal = try c.decodeIfPresent(Bool.self, forKey: .isLocal) ?? false
        self.connectionState = try c.decodeIfPresent(String.self, forKey: .connectionState) ?? "disconnected"
        self.hcVersion = try c.decodeIfPresent(String.self, forKey: .hcVersion)
        self.error = try c.decodeIfPresent(String.self, forKey: .error)
        self.terminals = try c.decodeIfPresent([AgentTerminalDTO].self, forKey: .terminals) ?? []
        self.templates = try c.decodeIfPresent([AgentTemplateDTO].self, forKey: .templates) ?? []
    }

    public var isConnected: Bool {
        connectionState.lowercased() == "connected"
    }

    public var isConnecting: Bool {
        let lower = connectionState.lowercased()
        return lower == "connecting" || lower == "reconnecting"
    }

    public var sortedTerminals: [AgentTerminalDTO] {
        AgentTerminalDTO.sortedBySeverity(terminals)
    }

    public var liveCount: Int {
        terminals.filter(\.isLive).count
    }

    public var blockedCount: Int {
        terminals.filter { $0.effectiveWorkState == .blocked }.count
    }

    public var attentionCount: Int {
        terminals.filter { $0.effectiveWorkState.needsAttention }.count
    }

    public var workingCount: Int {
        terminals.filter { $0.effectiveWorkState == .working }.count
    }

    public var doneCount: Int {
        terminals.filter { $0.effectiveWorkState == .done }.count
    }

    public func terminal(address: String) -> AgentTerminalDTO? {
        terminals.first { $0.address == address }
    }
}

/// Matches Rust `herdr::protocol::AgentNotificationPayload`.
public struct AgentNotificationDTO: Codable, Equatable, Hashable, Sendable {
    public var machineId: String
    public var displayName: String
    public var terminalAddress: String
    public var terminalTitle: String
    public var state: String
    public var kind: String?
    public var msg: String?

    public enum CodingKeys: String, CodingKey {
        case machineId = "machine_id"
        case displayName = "display_name"
        case terminalAddress = "terminal_address"
        case terminalTitle = "terminal_title"
        case state
        case kind
        case msg
    }

    public init(
        machineId: String,
        displayName: String,
        terminalAddress: String,
        terminalTitle: String,
        state: String,
        kind: String? = nil,
        msg: String? = nil
    ) {
        self.machineId = machineId
        self.displayName = displayName
        self.terminalAddress = terminalAddress
        self.terminalTitle = terminalTitle
        self.state = state
        self.kind = kind
        self.msg = msg
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.machineId = try c.decode(String.self, forKey: .machineId)
        self.displayName = try c.decodeIfPresent(String.self, forKey: .displayName) ?? machineId
        self.terminalAddress = try c.decode(String.self, forKey: .terminalAddress)
        self.terminalTitle = try c.decodeIfPresent(String.self, forKey: .terminalTitle) ?? terminalAddress
        self.state = try c.decodeIfPresent(String.self, forKey: .state) ?? "idle"
        self.kind = try c.decodeIfPresent(String.self, forKey: .kind)
        self.msg = try c.decodeIfPresent(String.self, forKey: .msg)
    }

    public var workState: AgentWorkState {
        AgentWorkState(rawStatus: state)
    }
}

/// Matches Rust `herdr::protocol::AgentAttachStatePayload`.
public struct AgentAttachStateDTO: Codable, Equatable, Hashable, Sendable {
    public var attachId: UInt64
    public var machineId: String
    public var terminalAddress: String
    public var state: String
    public var cols: Int
    public var rows: Int
    public var error: String?

    public enum CodingKeys: String, CodingKey {
        case attachId = "attach_id"
        case machineId = "machine_id"
        case terminalAddress = "terminal_address"
        case state
        case cols
        case rows
        case error
    }

    public init(
        attachId: UInt64,
        machineId: String,
        terminalAddress: String,
        state: String,
        cols: Int = 80,
        rows: Int = 24,
        error: String? = nil
    ) {
        self.attachId = attachId
        self.machineId = machineId
        self.terminalAddress = terminalAddress
        self.state = state
        self.cols = cols
        self.rows = rows
        self.error = error
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.attachId = try c.decode(UInt64.self, forKey: .attachId)
        self.machineId = try c.decode(String.self, forKey: .machineId)
        self.terminalAddress = try c.decode(String.self, forKey: .terminalAddress)
        self.state = try c.decodeIfPresent(String.self, forKey: .state) ?? "closed"
        self.cols = try c.decodeIfPresent(Int.self, forKey: .cols) ?? 80
        self.rows = try c.decodeIfPresent(Int.self, forKey: .rows) ?? 24
        self.error = try c.decodeIfPresent(String.self, forKey: .error)
    }
}

/// Matches Rust `herdr::protocol::AgentFilePutResultPayload`.
public struct AgentFilePutResultDTO: Identifiable, Codable, Equatable, Hashable, Sendable {
    public var id: UInt64 { requestId }

    public var requestId: UInt64
    public var machineId: String
    public var terminalAddress: String
    public var path: String?
    public var bytes: UInt64?
    public var error: String?

    public enum CodingKeys: String, CodingKey {
        case requestId = "request_id"
        case machineId = "machine_id"
        case terminalAddress = "terminal_address"
        case path
        case bytes
        case error
    }

    public init(
        requestId: UInt64,
        machineId: String,
        terminalAddress: String,
        path: String? = nil,
        bytes: UInt64? = nil,
        error: String? = nil
    ) {
        self.requestId = requestId
        self.machineId = machineId
        self.terminalAddress = terminalAddress
        self.path = path
        self.bytes = bytes
        self.error = error
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.requestId = try c.decode(UInt64.self, forKey: .requestId)
        self.machineId = try c.decode(String.self, forKey: .machineId)
        self.terminalAddress = try c.decode(String.self, forKey: .terminalAddress)
        self.path = try c.decodeIfPresent(String.self, forKey: .path)
        self.bytes = try c.decodeIfPresent(UInt64.self, forKey: .bytes)
        self.error = try c.decodeIfPresent(String.self, forKey: .error)
    }

    public var isSuccess: Bool {
        error == nil && path != nil
    }

    public var formattedByteCount: String {
        guard let bytes else { return "" }
        let formatter = ByteCountFormatter()
        formatter.allowedUnits = [.useBytes, .useKB, .useMB, .useGB]
        formatter.countStyle = .file
        return formatter.string(fromByteCount: Int64(min(bytes, UInt64(Int64.max))))
    }
}

// MARK: - Launch Request Payload

/// Decoupled request produced by `NewAgentTerminalSheet` to launch a terminal/agent via `terminal.run`.
public struct NewAgentTerminalRequest: Codable, Equatable, Hashable, Sendable {
    public var machineId: String
    public var template: String?
    public var command: String?
    public var cwd: String?
    public var name: String?
    public var initialPrompt: String?

    public init(
        machineId: String,
        template: String? = nil,
        command: String? = nil,
        cwd: String? = nil,
        name: String? = nil,
        initialPrompt: String? = nil
    ) {
        self.machineId = machineId
        self.template = template
        self.command = command
        self.cwd = cwd
        self.name = name
        self.initialPrompt = initialPrompt
    }

    /// Splits a shell-like command line into argv tokens, honoring single quotes, double quotes,
    /// and backslash escapes so arguments containing spaces or quotes are preserved cleanly.
    public static func splitShellArguments(_ command: String) -> [String] {
        var args: [String] = []
        var current = ""
        var inToken = false
        var inSingleQuote = false
        var inDoubleQuote = false
        var escaping = false

        for ch in command {
            if escaping {
                current.append(ch)
                inToken = true
                escaping = false
                continue
            }

            if inSingleQuote {
                if ch == "'" {
                    inSingleQuote = false
                } else {
                    current.append(ch)
                }
                inToken = true
                continue
            }

            if inDoubleQuote {
                if ch == "\"" {
                    inDoubleQuote = false
                } else if ch == "\\" {
                    escaping = true
                } else {
                    current.append(ch)
                }
                inToken = true
                continue
            }

            switch ch {
            case "\\":
                escaping = true
                inToken = true
            case "'":
                inSingleQuote = true
                inToken = true
            case "\"":
                inDoubleQuote = true
                inToken = true
            case _ where ch.isWhitespace:
                if inToken {
                    args.append(current)
                    current.removeAll(keepingCapacity: true)
                    inToken = false
                }
            default:
                current.append(ch)
                inToken = true
            }
        }

        if escaping {
            current.append("\\")
            inToken = true
        }
        if inToken {
            args.append(current)
        }
        return args
    }

    /// Serializes into the JSON object expected by `herdr` `terminal.run` RPC (`params_json`).
    public func toRunParamsJSON() -> String {
        var obj: [String: Any] = [:]
        if let template = template?.trimmingCharacters(in: .whitespacesAndNewlines), !template.isEmpty {
            obj["template"] = template
        }
        if let command = command?.trimmingCharacters(in: .whitespacesAndNewlines), !command.isEmpty {
            let parts = Self.splitShellArguments(command)
            if !parts.isEmpty {
                obj["argv"] = parts
            }
        }
        if let cwd = cwd?.trimmingCharacters(in: .whitespacesAndNewlines), !cwd.isEmpty {
            obj["cwd"] = cwd
        }
        if let name = name?.trimmingCharacters(in: .whitespacesAndNewlines), !name.isEmpty {
            obj["name"] = name
        }
        if let prompt = initialPrompt?.trimmingCharacters(in: .whitespacesAndNewlines), !prompt.isEmpty {
            obj["prompt"] = prompt
        }
        guard let data = try? JSONSerialization.data(withJSONObject: obj, options: [.sortedKeys, .withoutEscapingSlashes]),
              let json = String(data: data, encoding: .utf8) else {
            return "{}"
        }
        return json
    }
}

// MARK: - RFC 5737 Safe Fixtures

public enum AgentFixtures {
    /// Rich multi-machine coding agent fleet using strictly RFC 5737 synthetic addresses & hostnames.
    public static func sampleMachines() -> [AgentMachineDTO] {
        let baseMs: UInt64 = 1_764_500_000_000

        let macTemplates = [
            AgentTemplateDTO(
                name: "claude",
                description: "Claude Code interactive coding agent",
                command: "claude"
            ),
            AgentTemplateDTO(
                name: "codex",
                description: "OpenAI Codex CLI autonomous worker",
                command: "codex"
            ),
            AgentTemplateDTO(
                name: "opencode",
                description: "OpenCode terminal coding assistant",
                command: "opencode"
            ),
            AgentTemplateDTO(
                name: "zsh",
                description: "Interactive login shell",
                command: "/bin/zsh -l"
            ),
        ]

        let linuxTemplates = [
            AgentTemplateDTO(
                name: "claude",
                description: "Claude Code on Linux build node",
                command: "claude"
            ),
            AgentTemplateDTO(
                name: "codex",
                description: "Codex CLI on Linux build node",
                command: "codex"
            ),
            AgentTemplateDTO(
                name: "bash",
                description: "Interactive bash shell",
                command: "/bin/bash -l"
            ),
        ]

        let winTemplates = [
            AgentTemplateDTO(
                name: "codex",
                description: "Codex CLI (Windows Medium-IL)",
                command: "codex.exe"
            ),
            AgentTemplateDTO(
                name: "claude",
                description: "Claude Code (Windows)",
                command: "claude.exe"
            ),
            AgentTemplateDTO(
                name: "pwsh",
                description: "PowerShell 7 session",
                command: "pwsh.exe"
            ),
        ]

        let localMac = AgentMachineDTO(
            machineId: "local",
            displayName: "Studio MacBook Pro",
            isLocal: true,
            connectionState: "connected",
            hcVersion: "0.4.2",
            error: nil,
            terminals: [
                AgentTerminalDTO(
                    address: "t-local-claude",
                    name: "claude-release",
                    argv: ["claude"],
                    cwd: "/Users/alex/code/remoters",
                    state: "live",
                    status: AgentStatusDTO(
                        state: "blocked",
                        kind: "permission",
                        msg: "Approve running `swift test --filter AgentsConsoleTests`?",
                        title: "Claude Code · v0.5.0 Console",
                        app: "claude"
                    ),
                    statusMs: baseMs + 42_000,
                    title: "Claude Code · v0.5.0 Console",
                    cols: 120,
                    rows: 36,
                    createdMs: baseMs,
                    template: "claude",
                    labels: ["repo": "remoters", "track": "console-ui"],
                    foreground: AgentForegroundDTO(
                        pid: 48210,
                        name: "claude",
                        argv: ["claude", "--model", "opus"],
                        cwd: "/Users/alex/code/remoters"
                    ),
                    pid: 48201,
                    keep: true,
                    turn: 14
                ),
                AgentTerminalDTO(
                    address: "t-local-codex",
                    name: "codex-vt",
                    argv: ["codex"],
                    cwd: "/Users/alex/code/remoters/apps/macos",
                    state: "live",
                    status: AgentStatusDTO(
                        state: "working",
                        kind: "tool",
                        msg: "Compiling GhosttyTerminalView & running VT reflow tests",
                        title: "Codex · libghostty-vt Bridge",
                        app: "codex",
                        progress: 68
                    ),
                    statusMs: baseMs + 39_000,
                    title: "Codex · libghostty-vt Bridge",
                    cols: 120,
                    rows: 36,
                    createdMs: baseMs + 5_000,
                    template: "codex",
                    labels: ["repo": "remoters"],
                    foreground: AgentForegroundDTO(
                        pid: 49012,
                        name: "swift-test",
                        argv: ["swift", "test"],
                        cwd: "/Users/alex/code/remoters/apps/macos"
                    ),
                    pid: 48990,
                    keep: true,
                    turn: 9
                ),
                AgentTerminalDTO(
                    address: "t-local-review",
                    name: "pr-audit",
                    argv: ["opencode"],
                    cwd: "/Users/alex/code/remoters",
                    state: "live",
                    status: AgentStatusDTO(
                        state: "done",
                        kind: "summary",
                        msg: "ABI parity audit passed (0 breaking changes)",
                        title: "OpenCode · FFI ABI Audit",
                        app: "opencode"
                    ),
                    statusMs: baseMs + 28_000,
                    title: "OpenCode · FFI ABI Audit",
                    cols: 100,
                    rows: 32,
                    createdMs: baseMs + 2_000,
                    template: "opencode",
                    foreground: AgentForegroundDTO(
                        pid: 47812,
                        name: "opencode",
                        argv: ["opencode"],
                        cwd: "/Users/alex/code/remoters"
                    ),
                    pid: 47800,
                    turn: 6
                ),
                AgentTerminalDTO(
                    address: "t-local-zsh",
                    name: "shell",
                    argv: ["/bin/zsh", "-l"],
                    cwd: "/Users/alex/code/remoters",
                    state: "live",
                    status: AgentStatusDTO(state: "idle"),
                    statusMs: baseMs + 10_000,
                    title: "zsh · remoters",
                    cols: 120,
                    rows: 36,
                    createdMs: baseMs - 60_000,
                    template: "zsh",
                    foreground: AgentForegroundDTO(
                        pid: 46100,
                        name: "zsh",
                        argv: ["-zsh"],
                        cwd: "/Users/alex/code/remoters"
                    ),
                    pid: 46100,
                    turn: 1
                ),
            ],
            templates: macTemplates
        )

        let renderRig = AgentMachineDTO(
            machineId: "dev-render-03",
            displayName: "Render Rig · 198.51.100.14",
            isLocal: false,
            connectionState: "connected",
            hcVersion: "0.4.2",
            error: nil,
            terminals: [
                AgentTerminalDTO(
                    address: "t-linux-cargo",
                    name: "herdr-hub",
                    argv: ["claude"],
                    cwd: "/home/alex/work/remoters",
                    state: "live",
                    status: AgentStatusDTO(
                        state: "working",
                        kind: "exec",
                        msg: "Running cargo test --locked -p remoters-desktop-engine",
                        title: "Claude · AgentHub QUIC Mux",
                        app: "claude",
                        progress: 82
                    ),
                    statusMs: baseMs + 40_000,
                    title: "Claude · AgentHub QUIC Mux",
                    cols: 132,
                    rows: 40,
                    createdMs: baseMs + 1_000,
                    template: "claude",
                    foreground: AgentForegroundDTO(
                        pid: 9124,
                        name: "cargo",
                        argv: ["cargo", "test", "--locked"],
                        cwd: "/home/alex/work/remoters"
                    ),
                    pid: 9080,
                    keep: true,
                    turn: 11
                ),
                AgentTerminalDTO(
                    address: "t-linux-bench",
                    name: "pacer-bench",
                    argv: ["/bin/bash", "-lc", "cargo bench"],
                    cwd: "/home/alex/work/remoters",
                    state: "finished",
                    status: nil,
                    statusMs: baseMs - 12_000,
                    title: "QUIC Pacer Benchmark",
                    cols: 120,
                    rows: 36,
                    createdMs: baseMs - 90_000,
                    finishedMs: baseMs - 12_000,
                    exitCode: 0,
                    template: "bash",
                    pid: 8820,
                    reason: "exited",
                    turn: 1
                ),
            ],
            templates: linuxTemplates
        )

        let winBox = AgentMachineDTO(
            machineId: "dev-win11-02",
            displayName: "Win11 Workstation · 198.51.100.28",
            isLocal: false,
            connectionState: "connected",
            hcVersion: "0.4.2",
            error: nil,
            terminals: [
                AgentTerminalDTO(
                    address: "t-win-codex",
                    name: "wgc-atlas",
                    argv: ["codex.exe"],
                    cwd: "C:\\Users\\alex\\src\\remoters",
                    state: "live",
                    status: AgentStatusDTO(
                        state: "blocked",
                        kind: "question",
                        msg: "Select NVENC or AMF hardware profile for 4K capture?",
                        title: "Codex · WGC Atlas Capture",
                        app: "codex"
                    ),
                    statusMs: baseMs + 41_500,
                    title: "Codex · WGC Atlas Capture",
                    cols: 120,
                    rows: 34,
                    createdMs: baseMs + 3_000,
                    template: "codex",
                    foreground: AgentForegroundDTO(
                        pid: 14220,
                        name: "codex.exe",
                        argv: ["codex.exe"],
                        cwd: "C:\\Users\\alex\\src\\remoters"
                    ),
                    pid: 14200,
                    keep: true,
                    turn: 7
                ),
                AgentTerminalDTO(
                    address: "t-win-pwsh",
                    name: "pwsh-dev",
                    argv: ["pwsh.exe"],
                    cwd: "C:\\Users\\alex\\src\\remoters",
                    state: "live",
                    status: AgentStatusDTO(state: "idle"),
                    statusMs: baseMs + 15_000,
                    title: "PowerShell 7 · Medium-IL",
                    cols: 120,
                    rows: 34,
                    createdMs: baseMs - 40_000,
                    template: "pwsh",
                    foreground: AgentForegroundDTO(
                        pid: 13804,
                        name: "pwsh.exe",
                        argv: ["pwsh.exe"],
                        cwd: "C:\\Users\\alex\\src\\remoters"
                    ),
                    pid: 13804,
                    turn: 2
                ),
            ],
            templates: winTemplates
        )

        return [localMac, renderRig, winBox]
    }

    /// Sample file transfer landing result for testing the `terminal.put` toast banner.
    public static func sampleFilePutResult() -> AgentFilePutResultDTO {
        AgentFilePutResultDTO(
            requestId: 101,
            machineId: "dev-render-03",
            terminalAddress: "t-linux-cargo",
            path: "/tmp/herdr-uploads/crash-trace-198-51-100-14.log",
            bytes: 184_320,
            error: nil
        )
    }
}
