import AppKit
import CRemotersDesktop
import Foundation
import SwiftUI
import Testing
@testable import RemotersApp

@Suite("Agents Console UI & SplitPaneTree Tests")
struct AgentsConsoleTests {

    // MARK: - AgentModels JSON Decoding & Helpers

    @Test("Decode full Rust herdr AgentMachineSnapshot JSON payload")
    func decodeFullAgentMachineSnapshotJSON() throws {
        let json = """
        [
          {
            "machine_id": "dev-render-03",
            "display_name": "Render Rig",
            "is_local": false,
            "connection_state": "connected",
            "hc_version": "0.4.2",
            "error": null,
            "terminals": [
              {
                "address": "t-42",
                "name": "claude-main",
                "argv": ["claude", "--model", "opus"],
                "cwd": "/home/alex/code/remoters",
                "state": "live",
                "status": {
                  "state": "blocked",
                  "kind": "permission",
                  "msg": "Allow cargo test?",
                  "title": "Claude · Cargo",
                  "app": "claude",
                  "progress": 45
                },
                "status_ms": 1764500042000,
                "title": "Claude · Cargo",
                "cols": 132,
                "rows": 40,
                "created_ms": 1764500000000,
                "finished_ms": null,
                "exit_code": null,
                "template": "claude",
                "labels": {"env": "ci", "repo": "remoters"},
                "foreground": {
                  "pid": 9102,
                  "name": "cargo",
                  "argv": ["cargo", "test"],
                  "cwd": "/home/alex/code/remoters/crates"
                },
                "pid": 9001,
                "keep": true,
                "reason": null,
                "turn": 8
              }
            ],
            "templates": [
              {
                "name": "claude",
                "description": "Claude Code",
                "command": "claude",
                "error": null
              }
            ]
          }
        ]
        """

        let machines = try JSONDecoder().decode([AgentMachineDTO].self, from: Data(json.utf8))
        #expect(machines.count == 1)

        let machine = machines[0]
        #expect(machine.machineId == "dev-render-03")
        #expect(machine.displayName == "Render Rig")
        #expect(machine.isLocal == false)
        #expect(machine.isConnected == true)
        #expect(machine.hcVersion == "0.4.2")
        #expect(machine.templates.count == 1)
        #expect(machine.templates[0].name == "claude")
        #expect(machine.liveCount == 1)
        #expect(machine.blockedCount == 1)

        let term = try #require(machine.terminals.first)
        #expect(term.address == "t-42")
        #expect(term.name == "claude-main")
        #expect(term.cols == 132)
        #expect(term.rows == 40)
        #expect(term.createdMs == 1_764_500_000_000)
        #expect(term.statusMs == 1_764_500_042_000)
        #expect(term.keep == true)
        #expect(term.turn == 8)
        #expect(term.labels["repo"] == "remoters")
        #expect(term.effectiveWorkState == .blocked)
        #expect(term.status?.progress == 45)
        #expect(term.foreground?.pid == 9102)
        #expect(term.shortCwd == "~/code/remoters/crates")
        #expect(term.displayTitle == "Claude · Cargo")
    }

    @Test("Decode notification, attach state, and file-put DTOs including partial defaults")
    func decodeNotificationAttachAndFilePutDTOs() throws {
        let noteJson = """
        {
          "machine_id": "local",
          "display_name": "Studio Mac",
          "terminal_address": "t-1",
          "terminal_title": "Codex",
          "state": "blocked",
          "kind": "permission",
          "msg": "Run deploy script?"
        }
        """
        let note = try JSONDecoder().decode(AgentNotificationDTO.self, from: Data(noteJson.utf8))
        #expect(note.machineId == "local")
        #expect(note.terminalAddress == "t-1")
        #expect(note.workState == .blocked)
        #expect(note.kind == "permission")

        let attachJson = """
        {
          "attach_id": 77,
          "machine_id": "dev-render-03",
          "terminal_address": "t-42",
          "state": "attached",
          "cols": 120,
          "rows": 36
        }
        """
        let attach = try JSONDecoder().decode(AgentAttachStateDTO.self, from: Data(attachJson.utf8))
        #expect(attach.attachId == 77)
        #expect(attach.cols == 120)
        #expect(attach.error == nil)

        let putOkJson = """
        {
          "request_id": 9,
          "machine_id": "dev-render-03",
          "terminal_address": "t-42",
          "path": "/tmp/herdr/trace.log",
          "bytes": 65536
        }
        """
        let putOk = try JSONDecoder().decode(AgentFilePutResultDTO.self, from: Data(putOkJson.utf8))
        #expect(putOk.requestId == 9)
        #expect(putOk.isSuccess == true)
        #expect(putOk.path == "/tmp/herdr/trace.log")
        #expect(!putOk.formattedByteCount.isEmpty)

        let putErrJson = """
        {
          "request_id": 10,
          "machine_id": "dev-render-03",
          "terminal_address": "t-42",
          "error": "Permission denied"
        }
        """
        let putErr = try JSONDecoder().decode(AgentFilePutResultDTO.self, from: Data(putErrJson.utf8))
        #expect(putErr.isSuccess == false)
        #expect(putErr.error == "Permission denied")

        // Minimal terminal payload uses safe defaults
        let minimalTerm = try JSONDecoder().decode(AgentTerminalDTO.self, from: Data(#"{"address":"t-min"}"#.utf8))
        #expect(minimalTerm.address == "t-min")
        #expect(minimalTerm.isLive == true)
        #expect(minimalTerm.effectiveWorkState == .idle)
        #expect(minimalTerm.displayTitle == "t-min")
    }

    @Test("Terminal severity sorting enforces blocked > error > working > done > idle > finished")
    func terminalSeveritySortingAndDisplayTitleFallbacks() {
        let finished = AgentTerminalDTO(
            address: "t-fin",
            state: "finished",
            // Even if a stale blocked status lingers, finished lifecycle wins
            status: AgentStatusDTO(state: "blocked"),
            createdMs: 999
        )
        let idle = AgentTerminalDTO(address: "t-idle", state: "live", status: AgentStatusDTO(state: "idle"), createdMs: 500)
        let done = AgentTerminalDTO(address: "t-done", state: "live", status: AgentStatusDTO(state: "done"), createdMs: 400)
        let working = AgentTerminalDTO(address: "t-work", state: "live", status: AgentStatusDTO(state: "working"), createdMs: 300)
        let errored = AgentTerminalDTO(address: "t-err", state: "live", status: AgentStatusDTO(state: "error"), createdMs: 200)
        let blocked = AgentTerminalDTO(address: "t-blk", state: "live", status: AgentStatusDTO(state: "blocked"), createdMs: 100)

        let sorted = AgentTerminalDTO.sortedBySeverity([finished, idle, done, working, errored, blocked])
        #expect(sorted.map(\.address) == ["t-blk", "t-err", "t-work", "t-done", "t-idle", "t-fin"])
        #expect(finished.effectiveWorkState == .finished)

        // Display title fallbacks & Windows path abbreviation
        let fallbackName = AgentTerminalDTO(address: "t-a", name: "my-agent", cwd: "C:\\Users\\alex\\src\\app")
        #expect(fallbackName.displayTitle == "my-agent")
        #expect(fallbackName.shortCwd == "~\\src\\app")

        let fallbackStatusTitle = AgentTerminalDTO(address: "t-b", status: AgentStatusDTO(state: "working", title: "Status Title"))
        #expect(fallbackStatusTitle.displayTitle == "Status Title")

        let req = NewAgentTerminalRequest(
            machineId: "local",
            template: "claude",
            cwd: "~/code/remoters",
            name: "console-ui",
            initialPrompt: "Run tests"
        )
        let paramsJson = req.toRunParamsJSON()
        #expect(paramsJson.contains("\"template\":\"claude\""))
        #expect(paramsJson.contains("\"cwd\":\"~/code/remoters\""))
        #expect(paramsJson.contains("\"name\":\"console-ui\""))
    }

    @Test("Sample fixtures use RFC 5737 addresses only and cover multi-machine states")
    func sampleFixturesRFC5737Compliance() throws {
        let machines = AgentFixtures.sampleMachines()
        #expect(machines.count == 3)
        #expect(machines.contains { $0.isLocal })
        #expect(machines.contains { $0.blockedCount > 0 })
        #expect(machines.contains { $0.workingCount > 0 })
        #expect(machines.contains { $0.doneCount > 0 })

        let encoded = String(decoding: try JSONEncoder().encode(machines), as: UTF8.self)
        #expect(!encoded.contains("192.168."))
        #expect(!encoded.contains("10.0."))
        #expect(!encoded.contains("172.16."))
        #expect(encoded.contains("198.51.100."))
    }

    // MARK: - SplitPaneTree Operations

    @Test("SplitPaneLayout nested splits, ratio clamping, replaceContent, and Codable round-trip")
    func splitPaneNestedSplitsAndRatioClamping() throws {
        var layout = SplitPaneLayout()
        #expect(layout.isEmpty)
        #expect(layout.allLeaves().isEmpty)

        let p1 = layout.splitFocused(
            axis: .horizontal,
            newContent: .agentTerminal(machineId: "local", terminalAddress: "t1")
        )
        #expect(layout.focusedPaneId == p1)
        #expect(layout.allLeaves().count == 1)
        #expect(layout.containsTerminal(machineId: "local", address: "t1"))

        let p2 = layout.splitFocused(
            axis: .horizontal,
            newContent: .agentTerminal(machineId: "dev-render-03", terminalAddress: "t2")
        )
        #expect(layout.focusedPaneId == p2)

        let p3 = layout.splitFocused(
            axis: .vertical,
            newContent: .remoteDesktop(deviceId: "dev-win11-02", sessionId: 42)
        )
        #expect(layout.focusedPaneId == p3)
        #expect(layout.allLeaves().map(\.id) == [p1, p2, p3])
        #expect(layout.containsTerminal(machineId: "dev-render-03", address: "t2"))
        #expect(!layout.containsTerminal(machineId: "local", address: "missing"))

        // Ratio clamping on root split
        guard case .split(let rootSplitId, _, _, _, _) = layout.root else {
            Issue.record("Expected root to be a split node")
            return
        }
        layout.updateRatio(splitId: rootSplitId, ratio: 0.02)
        if case .split(_, _, let clampedLow, _, _) = layout.root {
            #expect(abs(clampedLow - SplitNode.minRatio) < 0.0001)
        }
        layout.updateRatio(splitId: rootSplitId, ratio: 0.98)
        if case .split(_, _, let clampedHigh, _, _) = layout.root {
            #expect(abs(clampedHigh - SplitNode.maxRatio) < 0.0001)
        }
        layout.updateRatio(splitId: rootSplitId, ratio: .nan)
        if case .split(_, _, let fallbackMid, _, _) = layout.root {
            #expect(abs(fallbackMid - 0.5) < 0.0001)
        }
        layout.updateRatio(splitId: rootSplitId, ratio: 0.6)
        if case .split(_, _, let validRatio, _, _) = layout.root {
            #expect(abs(validRatio - 0.6) < 0.0001)
        }

        // Replace content
        layout.replaceContent(paneId: p3, content: .agentTerminal(machineId: "dev-win11-02", terminalAddress: "t-win"))
        #expect(layout.containsTerminal(machineId: "dev-win11-02", address: "t-win"))

        // Codable round-trip
        let data = try JSONEncoder().encode(layout)
        let decoded = try JSONDecoder().decode(SplitPaneLayout.self, from: data)
        #expect(decoded == layout)
    }

    @Test("SplitPaneLayout closePane collapses sibling cleanly without degenerate splits")
    func splitPaneCloseCollapsesCleanly() {
        var layout = SplitPaneLayout()
        let p1 = layout.splitFocused(axis: .horizontal, newContent: .agentTerminal(machineId: "local", terminalAddress: "t1"))
        let p2 = layout.splitFocused(axis: .horizontal, newContent: .agentTerminal(machineId: "local", terminalAddress: "t2"))
        let p3 = layout.splitFocused(axis: .vertical, newContent: .agentTerminal(machineId: "local", terminalAddress: "t3"))

        // Close p3 (focused) -> right branch collapses cleanly to leaf(p2), focus transfers
        layout.closePane(id: p3)
        #expect(layout.allLeaves().map(\.id) == [p1, p2])
        #expect(layout.focusedPaneId == p2)
        if case .split(_, _, _, let first, let second) = layout.root {
            if case .leaf(let fid, _) = first, case .leaf(let sid, _) = second {
                #expect(fid == p1)
                #expect(sid == p2)
            } else {
                Issue.record("Expected sibling split to collapse into a direct leaf")
            }
        } else {
            Issue.record("Expected root to remain a 2-leaf split")
        }

        // Close p1 -> root collapses cleanly directly to leaf(p2)
        layout.closePane(id: p1)
        if case .leaf(let remainingId, _) = layout.root {
            #expect(remainingId == p2)
        } else {
            Issue.record("Expected root to collapse cleanly to a single leaf")
        }
        #expect(layout.focusedPaneId == p2)

        // Close last pane -> empty layout
        layout.closePane(id: p2)
        #expect(layout.root == nil)
        #expect(layout.focusedPaneId == nil)
        #expect(layout.isEmpty)
    }

    @Test("SplitPaneLayout focusNext, focusPrevious, and spatial focusDirection navigation")
    func splitPaneFocusNavigation() {
        // Layout: [ p1 (left) | [ p2 (top-right) / p3 (bottom-right) ] ]
        let p1 = PaneID()
        let p2 = PaneID()
        let p3 = PaneID()
        let root = SplitNode.split(
            id: UUID(),
            axis: .horizontal,
            ratio: 0.5,
            first: .leaf(id: p1, content: .agentTerminal(machineId: "local", terminalAddress: "t1")),
            second: .split(
                id: UUID(),
                axis: .vertical,
                ratio: 0.5,
                first: .leaf(id: p2, content: .agentTerminal(machineId: "local", terminalAddress: "t2")),
                second: .leaf(id: p3, content: .agentTerminal(machineId: "local", terminalAddress: "t3"))
            )
        )
        var layout = SplitPaneLayout(root: root, focusedPaneId: p1)

        // Wraparound next/previous
        layout.focusNext()
        #expect(layout.focusedPaneId == p2)
        layout.focusNext()
        #expect(layout.focusedPaneId == p3)
        layout.focusNext()
        #expect(layout.focusedPaneId == p1)

        layout.focusPrevious()
        #expect(layout.focusedPaneId == p3)
        layout.focusPrevious()
        #expect(layout.focusedPaneId == p2)

        // Spatial navigation: p2 -> down -> p3 -> left -> p1 -> right -> p2/p3, p3 -> up -> p2
        layout.focusDirection(.down)
        #expect(layout.focusedPaneId == p3)

        layout.focusDirection(.left)
        #expect(layout.focusedPaneId == p1)

        layout.focusDirection(.right)
        #expect(layout.focusedPaneId == p2 || layout.focusedPaneId == p3)

        layout.focusedPaneId = p3
        layout.focusDirection(.up)
        #expect(layout.focusedPaneId == p2)

        // Moving past outer boundary is a safe no-op
        layout.focusedPaneId = p1
        layout.focusDirection(.left)
        #expect(layout.focusedPaneId == p1)
    }

    // MARK: - AgentNotificationManager

    @Test("AgentNotificationManager guards headless test environment and routes clicks cleanly")
    @MainActor
    func notificationManagerSafeHeadlessAndClickRouting() {
        // Under `swift test`, there is no `.app` bundle, so system notification center must be guarded off.
        #expect(AgentNotificationManager.isSystemNotificationCenterAvailable == false)

        let manager = AgentNotificationManager()
        manager.suppressSystemDelivery = true
        manager.configureSystemDelegateIfAvailable()
        manager.requestAuthorizationIfNeeded()

        var focusedTarget: (String, String)?
        manager.onFocusTerminal = { machineId, terminalAddress in
            focusedTarget = (machineId, terminalAddress)
        }

        // Non-notifiable states are ignored
        let workingNote = AgentNotificationDTO(
            machineId: "local",
            displayName: "Studio Mac",
            terminalAddress: "t-work",
            terminalTitle: "Codex",
            state: "working",
            msg: "Compiling..."
        )
        #expect(manager.post(workingNote) == nil)
        #expect(manager.deliveredHistory.isEmpty)

        // Blocked notification posts & records formatted content
        let blockedNote = AgentNotificationDTO(
            machineId: "dev-win11-02",
            displayName: "Win11 Workstation",
            terminalAddress: "t-win-codex",
            terminalTitle: "Codex · WGC",
            state: "blocked",
            kind: "permission",
            msg: "Approve build?"
        )
        let delivered = manager.post(blockedNote)
        #expect(delivered != nil)
        #expect(delivered?.title.contains("Win11 Workstation") == true)
        #expect(delivered?.body == "Approve build?")
        #expect(manager.deliveredHistory.count == 1)

        // Done notification (zh-CN)
        manager.isChinese = true
        let doneNote = AgentNotificationDTO(
            machineId: "local",
            displayName: "Studio Mac",
            terminalAddress: "t-done",
            terminalTitle: "OpenCode",
            state: "done"
        )
        let deliveredDone = manager.post(doneNote)
        #expect(deliveredDone?.title.contains("任务完成") == true)
        #expect(manager.deliveredHistory.count == 2)

        // Click routing via userInfo
        let handled = manager.handleNotificationResponse(userInfo: delivered!.userInfo)
        #expect(handled == true)
        #expect(focusedTarget?.0 == "dev-win11-02")
        #expect(focusedTarget?.1 == "t-win-codex")

        // Malformed userInfo returns false safely
        #expect(manager.handleNotificationResponse(userInfo: [:]) == false)
    }

    // MARK: - SwiftUI View Instantiation (Light & Dark Palettes)

    @Test("AgentsConsoleView, NewAgentTerminalSheet, and FilePutBanner instantiate cleanly in Light and Dark palettes")
    @MainActor
    func consoleViewsInstantiateInLightAndDarkPalettes() {
        let machines = AgentFixtures.sampleMachines()
        let filePut = AgentFixtures.sampleFilePutResult()
        let errorPut = AgentFilePutResultDTO(
            requestId: 102,
            machineId: "dev-render-03",
            terminalAddress: "t-linux-cargo",
            error: "Connection reset"
        )

        for palette in [AppPalette.light, AppPalette.dark] {
            var layout = AgentFixtures.sampleSplitLayout()
            let layoutBinding = Binding(
                get: { layout },
                set: { layout = $0 }
            )

            // Populated multi-pane console
            let consoleView = AgentsConsoleView(
                machines: machines,
                layout: layoutBinding,
                palette: palette,
                isChinese: false,
                recentFilePut: filePut
            )
            let consoleHost = NSHostingView(rootView: consoleView)
            consoleHost.frame = NSRect(x: 0, y: 0, width: 1280, height: 800)
            consoleHost.appearance = NSAppearance(named: palette.isDark ? .darkAqua : .aqua)
            consoleHost.layoutSubtreeIfNeeded()
            #expect(consoleHost.frame.width == 1280)
            #expect(consoleHost.frame.height == 800)

            // Empty-state console (quick-launch cards)
            var emptyLayout = SplitPaneLayout()
            let emptyBinding = Binding(
                get: { emptyLayout },
                set: { emptyLayout = $0 }
            )
            let emptyConsole = AgentsConsoleView(
                machines: machines,
                layout: emptyBinding,
                palette: palette,
                isChinese: false
            )
            let emptyHost = NSHostingView(rootView: emptyConsole)
            emptyHost.frame = NSRect(x: 0, y: 0, width: 1200, height: 760)
            emptyHost.appearance = NSAppearance(named: palette.isDark ? .darkAqua : .aqua)
            emptyHost.layoutSubtreeIfNeeded()
            #expect(emptyHost.frame.width == 1200)

            // New Terminal / Agent sheet
            let sheet = NewAgentTerminalSheet(
                machines: machines,
                initialMachineId: "local",
                initialTemplateName: "claude",
                palette: palette,
                isChinese: false,
                onCancel: {},
                onSubmit: { _ in }
            )
            let sheetHost = NSHostingView(rootView: sheet)
            sheetHost.frame = NSRect(x: 0, y: 0, width: 520, height: 560)
            sheetHost.appearance = NSAppearance(named: palette.isDark ? .darkAqua : .aqua)
            sheetHost.layoutSubtreeIfNeeded()
            #expect(sheetHost.frame.width == 520)

            if let captureDir = ProcessInfo.processInfo.environment["REMOTERS_CAPTURE_AGENTS_DIR"], !captureDir.isEmpty {
                let theme = palette.isDark ? "dark" : "light"
                Self.captureHostingView(consoleHost, to: "\(captureDir)/agents-console-\(theme).png")
                if palette.isDark {
                    Self.captureHostingView(emptyHost, to: "\(captureDir)/agents-console-empty-dark.png")
                    Self.captureHostingView(sheetHost, to: "\(captureDir)/agents-new-terminal-sheet-dark.png")
                }
            }

            // File-put error banner
            let banner = AgentFilePutBannerView(
                result: errorPut,
                palette: palette,
                isChinese: false,
                copied: false,
                onCopyPath: { _ in },
                onDismiss: {}
            )
            let bannerHost = NSHostingView(rootView: banner)
            bannerHost.frame = NSRect(x: 0, y: 0, width: 460, height: 64)
            bannerHost.layoutSubtreeIfNeeded()
            #expect(bannerHost.frame.height == 64)
        }
    }

    @MainActor
    private static func captureHostingView<V: View>(_ hostingView: NSHostingView<V>, to path: String) {
        let size = hostingView.frame.size
        let window = NSWindow(
            contentRect: NSRect(origin: .zero, size: size),
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        window.appearance = hostingView.appearance
        window.contentView = hostingView
        hostingView.layoutSubtreeIfNeeded()
        window.displayIfNeeded()
        RunLoop.current.run(until: Date().addingTimeInterval(0.05))
        hostingView.layoutSubtreeIfNeeded()

        guard let rep = hostingView.bitmapImageRepForCachingDisplay(in: hostingView.bounds) else { return }
        hostingView.cacheDisplay(in: hostingView.bounds, to: rep)
        guard let png = rep.representation(using: .png, properties: [:]) else { return }
        let url = URL(fileURLWithPath: path)
        try? FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? png.write(to: url)
    }

    @Test("NewAgentTerminalRequest preserves quoted and escaped arguments in toRunParamsJSON")
    func newAgentTerminalRequestQuotedArgs() throws {
        let req = NewAgentTerminalRequest(
            machineId: "local",
            command: #"claude --prompt "fix bug in 'foo bar'" --tag a\ b 'single "quoted"'"#,
            cwd: "/Users/alex/code/remoters"
        )
        let json = req.toRunParamsJSON()
        let obj = try #require(try JSONSerialization.jsonObject(with: Data(json.utf8)) as? [String: Any])
        let argv = try #require(obj["argv"] as? [String])
        #expect(argv == [
            "claude",
            "--prompt",
            "fix bug in 'foo bar'",
            "--tag",
            "a b",
            #"single "quoted""#,
        ])
    }

    @Test("EngineEventPacket decodes all agent events 600..604 and AppStore routes notifications and split desktop")
    @MainActor
    func agentEventDecodingAndAppStoreIntegration() throws {
        let machines = AgentFixtures.sampleMachines()
        let enc = JSONEncoder()

        let machinesPacket = EngineEventPacket(
            seq: 1,
            kind: UInt32(REMOTERS_EVENT_AGENT_MACHINES_UPDATED),
            sessionId: 0,
            payloadJSON: String(data: try enc.encode(machines), encoding: .utf8)
        )
        if case .machinesUpdated(let decoded) = machinesPacket.decodeAgentEvent() {
            #expect(decoded.count == machines.count)
        } else {
            Issue.record("Expected .machinesUpdated")
        }

        let termUpdatedPacket = EngineEventPacket(
            seq: 2,
            kind: UInt32(REMOTERS_EVENT_AGENT_TERMINALS_UPDATED),
            sessionId: 0,
            payloadJSON: String(data: try enc.encode(machines[0]), encoding: .utf8)
        )
        if case .terminalsUpdated(let m) = termUpdatedPacket.decodeAgentEvent() {
            #expect(m.machineId == "local")
        } else {
            Issue.record("Expected .terminalsUpdated")
        }

        let note = AgentNotificationDTO(
            machineId: "dev-render-03",
            displayName: "Render Rig",
            terminalAddress: "t-linux-cargo",
            terminalTitle: "Claude · AgentHub QUIC Mux",
            state: "blocked",
            kind: "permission",
            msg: "Allow cargo test?"
        )
        let notePacket = EngineEventPacket(
            seq: 3,
            kind: UInt32(REMOTERS_EVENT_AGENT_NOTIFICATION),
            sessionId: 0,
            payloadJSON: String(data: try enc.encode(note), encoding: .utf8)
        )
        if case .notification(let decodedNote) = notePacket.decodeAgentEvent() {
            #expect(decodedNote == note)
        } else {
            Issue.record("Expected .notification")
        }

        let attachDTO = AgentAttachStateDTO(
            attachId: 42,
            machineId: "local",
            terminalAddress: "t-local-claude",
            state: "attached",
            cols: 120,
            rows: 36,
            error: nil
        )
        let attachPacket = EngineEventPacket(
            seq: 4,
            kind: UInt32(REMOTERS_EVENT_AGENT_ATTACH_STATE),
            sessionId: 0,
            payloadJSON: String(data: try enc.encode(attachDTO), encoding: .utf8)
        )
        if case .attachState(let decodedAttach) = attachPacket.decodeAgentEvent() {
            #expect(decodedAttach.attachId == 42)
        } else {
            Issue.record("Expected .attachState")
        }

        let putDTO = AgentFixtures.sampleFilePutResult()
        let putPacket = EngineEventPacket(
            seq: 5,
            kind: UInt32(REMOTERS_EVENT_AGENT_FILE_PUT_RESULT),
            sessionId: 0,
            payloadJSON: String(data: try enc.encode(putDTO), encoding: .utf8)
        )
        if case .filePutResult(let decodedPut) = putPacket.decodeAgentEvent() {
            #expect(decodedPut == putDTO)
        } else {
            Issue.record("Expected .filePutResult")
        }

        // AppStore fixture + notification click routing + split desktop reuse
        let store = AppStore()
        store.agentNotificationManager.suppressSystemDelivery = true
        store.applyFixture(scene: "agents")
        #expect(store.activeTab == .agents)
        #expect(store.agentMachines.count == 3)
        #expect(store.totalBlockedAgentsCount == 2)
        #expect(store.agentSplitLayout.allLeaves().count == 3)
        #expect(store.agentFilePutBanner != nil)

        // Switching to Home then clicking a notification routes back to .agents and focuses the terminal.
        store.activeTab = .home
        store.handleAgentEvent(.notification(note))
        #expect(store.agentNotificationManager.deliveredHistory.count == 1)
        let handled = store.agentNotificationManager.handleNotificationResponse(
            userInfo: store.agentNotificationManager.deliveredHistory[0].userInfo
        )
        #expect(handled == true)
        #expect(store.activeTab == .agents)
        let focused = store.agentSplitLayout.focusedPaneId.flatMap { store.agentSplitLayout.content(for: $0) }
        #expect(focused == .agentTerminal(machineId: "dev-render-03", terminalAddress: "t-linux-cargo"))

        // Opening desktop for Render Rig with splitInAgents: false switches to its session tab.
        let renderMachine = try #require(store.agentMachines.first { $0.machineId == "dev-render-03" })
        store.openDesktopFromAgents(machine: renderMachine, splitInAgents: false)
        #expect(store.activeTab == .session(1))

        // Opening desktop with splitInAgents: true returns to .agents with sessionId bound.
        store.openDesktopFromAgents(machine: renderMachine, splitInAgents: true)
        #expect(store.activeTab == .agents)
        let desktopPane = try #require(store.agentSplitLayout.paneId(forRemoteDesktopDeviceId: "dev-render-03"))
        #expect(store.agentSplitLayout.content(for: desktopPane) == .remoteDesktop(deviceId: "dev-render-03", sessionId: 1))
    }

    @Test("GhosttyTerminalNSView preserves external session.onPtyReply for automaticInput routing")
    @MainActor
    func ghosttyViewPreservesExternalOnPtyReply() {
        let sessionA = GhosttyTerminalSession(cols: 80, rows: 24)
        var ptyReplies: [Data] = []
        sessionA.onPtyReply = { data in
            ptyReplies.append(data)
        }

        let view = GhosttyTerminalNSView(session: sessionA)
        var humanBytes: [Data] = []
        view.onSendBytes = { data, _ in
            humanBytes.append(data)
        }

        // Trigger Device Status Report (CSI 6 n) — must fire external `onPtyReply`, NOT `onSendBytes`.
        sessionA.feedText("\u{1B}[6n")
        #expect(ptyReplies.count == 1)
        #expect(humanBytes.isEmpty)

        // Swapping to another session must NOT clear sessionA's externally owned `onPtyReply`.
        let sessionB = GhosttyTerminalSession(cols: 80, rows: 24)
        view.session = sessionB
        #expect(sessionA.onPtyReply != nil)

        // Standalone sessionB (no external onPtyReply) still falls back to `view.onSendBytes`.
        sessionB.feedText("\u{1B}[6n")
        #expect(humanBytes.count == 1)
    }

    @Test("AppStore live agent attach attempts once per idle state and skips finished terminals")
    @MainActor
    func agentAttachDoesNotLoopOnRepeatedSwiftUIRenders() throws {
        let tmpDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("remoters-agent-attach-guard-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tmpDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmpDir) }

        let bridge = EngineBridge(configDir: tmpDir.path)
        let store = AppStore(bridge: bridge)
        store.bootstrapLiveEngine()
        defer {
            store.stopLiveTimers()
            bridge.shutdown()
        }

        let livePaneId = PaneID()
        let finishedPaneId = PaneID()
        let disconnectedMachine = AgentMachineDTO(
            machineId: "dev-unreachable-99",
            displayName: "Unreachable Rig",
            isLocal: false,
            connectionState: "connecting",
            terminals: [
                AgentTerminalDTO(address: "t-live-1", cwd: "/tmp", state: "live", title: "Live"),
                AgentTerminalDTO(address: "t-done-1", cwd: "/tmp", state: "finished", title: "Done"),
            ],
            templates: []
        )
        store.handleAgentEvent(.machinesUpdated([disconnectedMachine]))

        // Repeated calls simulating SwiftUI body re-renders must only attempt live attach ONCE.
        _ = store.ensureAgentTerminalSession(paneId: livePaneId, machineId: "dev-unreachable-99", terminalAddress: "t-live-1", palette: .dark)
        _ = store.ensureAgentTerminalSession(paneId: livePaneId, machineId: "dev-unreachable-99", terminalAddress: "t-live-1", palette: .dark)
        _ = store.ensureAgentTerminalSession(paneId: livePaneId, machineId: "dev-unreachable-99", terminalAddress: "t-live-1", palette: .dark)
        #expect(store.agentAttachAttemptCount(for: livePaneId) == 1)

        // Finished terminals must NEVER trigger live attach.
        _ = store.ensureAgentTerminalSession(paneId: finishedPaneId, machineId: "dev-unreachable-99", terminalAddress: "t-done-1", palette: .dark)
        _ = store.ensureAgentTerminalSession(paneId: finishedPaneId, machineId: "dev-unreachable-99", terminalAddress: "t-done-1", palette: .dark)
        #expect(store.agentAttachAttemptCount(for: finishedPaneId) == 0)

        // Machine transitioning into "connected" retries the failed live pane once, never the finished pane.
        var connectedMachine = disconnectedMachine
        connectedMachine.connectionState = "connected"
        store.handleAgentEvent(.machinesUpdated([connectedMachine]))
        #expect(store.agentAttachAttemptCount(for: livePaneId) == 2)
        #expect(store.agentAttachAttemptCount(for: finishedPaneId) == 0)

        // Subsequent SwiftUI re-renders still do NOT re-attempt.
        _ = store.ensureAgentTerminalSession(paneId: livePaneId, machineId: "dev-unreachable-99", terminalAddress: "t-live-1", palette: .dark)
        #expect(store.agentAttachAttemptCount(for: livePaneId) == 2)
    }
}
