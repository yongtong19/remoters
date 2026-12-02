import AppKit
import SwiftUI
import UniformTypeIdentifiers

// MARK: - Device Detail View

public struct DeviceDetailView: View {
    @Bindable public var store: AppStore
    public let device: DeviceRecord
    public let palette: AppPalette

    @State private var previewHovered = false
    @State private var previewHoverToken = UUID()

    private var s: L10nStrings { store.strings }

    private func connectToDevice() {
        let hostOs: HostOS = device.platform.lowercased().contains("win") ? .windows
            : (device.platform.lowercased().contains("lin") ? .linux : .macos)
        store.openNewSession(
            title: device.name,
            address: device.hostAddress ?? "",
            pairingCode: device.pairingCode ?? "",
            deviceId: device.deviceId,
            hostOs: hostOs
        )
    }

    public var body: some View {
        let p = palette
        let canConnect = device.online && device.sharing && (device.hostAddress != nil || device.relayAvailable)
        let statusLabel = device.online ? (device.sharing ? s.statusSharing : s.statusOnline) : s.statusOffline

        VStack(alignment: .leading, spacing: 18) {
            // Header
            HStack(spacing: 10) {
                Image(systemName: osSymbolName(for: device.platform))
                    .font(.system(size: 18, weight: .medium))
                    .foregroundStyle(p.muted)
                Text(device.name)
                    .font(.system(size: 20, weight: .semibold))
                    .foregroundStyle(p.ink)
                    .lineLimit(1)

                statusBadge(
                    label: statusLabel,
                    dotColor: device.online ? p.online : p.subtle,
                    p: p
                )
                if let group = device.groupName {
                    tagBadge(group, p: p)
                }
                if device.isShared {
                    tagBadge(device.viewOnly ? s.viewOnly : s.sharedBadge, p: p)
                }
                Spacer()
            }

            // Meta line
            HStack(spacing: 6) {
                Text(metaLine)
                    .font(.system(size: 12, design: .monospaced))
                    .foregroundStyle(p.muted)
                    .lineLimit(1)
            }

            // Screen preview card
            VStack(spacing: 0) {
                ZStack {
                    Button(action: connectToDevice) {
                        ZStack {
                            if !store.isLiveMode && device.online && device.sharing {
                                SyntheticDesktopView(
                                    hostTitle: device.name,
                                    hostAddress: device.hostAddress ?? "198.51.100.14:47821",
                                    isDark: p.isDark,
                                    compactPreview: true
                                )
                                .allowsHitTesting(false)
                            } else if store.isLiveMode, let previewImg = store.previewImage(forDeviceId: device.deviceId, hostAddress: device.hostAddress) {
                                Color.black.opacity(0.92)
                                Image(nsImage: previewImg)
                                    .resizable()
                                    .aspectRatio(contentMode: .fit)
                                    .allowsHitTesting(false)
                            } else {
                                p.surface
                                VStack(spacing: 8) {
                                    if store.isLiveMode && store.previewLoadingKeys.contains(device.deviceId) {
                                        ProgressView()
                                            .controlSize(.small)
                                    } else {
                                        Image(systemName: device.online ? "display" : "display.trianglebadge.exclamationmark")
                                            .font(.system(size: 24))
                                            .foregroundStyle(p.subtle)
                                    }
                                    Text(statusLabel)
                                        .font(.system(size: 13, weight: .medium))
                                        .foregroundStyle(p.muted)
                                }
                            }

                            if canConnect {
                                Color.black
                                    .opacity(previewHovered ? 0.22 : 0.0)
                                    .allowsHitTesting(false)
                                Label(s.enterDesktop, systemImage: "arrow.up.right.square")
                                    .font(.system(size: 12, weight: .semibold))
                                    .foregroundStyle(.white)
                                    .padding(.horizontal, 12)
                                    .padding(.vertical, 6)
                                    .background(.black.opacity(0.62), in: Capsule())
                                    .overlay(Capsule().stroke(.white.opacity(0.22), lineWidth: 1))
                                    .opacity(previewHovered ? 1 : 0)
                                    .scaleEffect(previewHovered ? 1.0 : 0.96)
                                    .allowsHitTesting(false)
                            }
                        }
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .disabled(!canConnect)
                    .help(canConnect ? s.enterDesktop : "")
                    .animation(.easeOut(duration: 0.14), value: previewHovered)
                    .onHover { hovering in
                        let active = hovering && canConnect
                        previewHovered = active
                        HoverCursorCoordinator.shared.setHovering(active, token: previewHoverToken)
                    }
                    .onChange(of: canConnect) { _, enabled in
                        if !enabled && previewHovered {
                            previewHovered = false
                            HoverCursorCoordinator.shared.setHovering(false, token: previewHoverToken)
                        }
                    }
                    .onDisappear {
                        previewHovered = false
                        HoverCursorCoordinator.shared.setHovering(false, token: previewHoverToken)
                    }

                    if store.isLiveMode && canConnect {
                        VStack {
                            HStack {
                                Spacer()
                                Button {
                                    store.ensurePreview(
                                        key: device.deviceId,
                                        hostAddress: device.hostAddress,
                                        pairingCode: device.pairingCode,
                                        force: true
                                    )
                                } label: {
                                    Image(systemName: "arrow.clockwise")
                                        .font(.system(size: 11.5, weight: .medium))
                                        .foregroundStyle(.white)
                                        .frame(width: 26, height: 26)
                                        .background(.black.opacity(0.55), in: Circle())
                                        .overlay(Circle().stroke(.white.opacity(0.18), lineWidth: 1))
                                }
                                .buttonStyle(.hoverSurface(shape: .circle))
                                .help(s.refreshPreview)
                                .padding(10)
                            }
                            Spacer()
                        }
                    }
                }
                .frame(height: 224)
                .clipped()

                Divider().overlay(p.border)

                HStack(spacing: 10) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(device.displayLabel.isEmpty ? device.platform.uppercased() : device.displayLabel)
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(p.ink)
                        if let encoder = device.encoderHint {
                            Text(encoder)
                                .font(.system(size: 11, design: .monospaced))
                                .foregroundStyle(p.subtle)
                        }
                    }
                    Spacer()

                    if let addr = device.hostAddress {
                        Button {
                            store.copyToClipboard(addr, feedback: s.addressCopied)
                        } label: {
                            Label(s.copyAddress, systemImage: "doc.on.doc")
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(p.muted)
                                .padding(.horizontal, 10)
                                .frame(height: 30)
                                .background(p.surface, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 7).stroke(p.border, lineWidth: 1))
                        }
                        .buttonStyle(.hoverSurface(shape: .roundedRect(7)))
                    }

                    if canConnect {
                        Button(action: connectToDevice) {
                            Label(s.enterDesktop, systemImage: "arrow.up.right.square")
                                .font(.system(size: 12.5, weight: .semibold))
                                .foregroundStyle(p.ctaText)
                                .padding(.horizontal, 14)
                                .frame(height: 30)
                                .background(p.ctaBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                        }
                        .buttonStyle(.hoverPrimary(shape: .roundedRect(7)))
                    }
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .background(p.canvas)
            }
            .clipShape(RoundedRectangle(cornerRadius: 11, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 11, style: .continuous).stroke(p.border, lineWidth: 1))

            // Offline Wake-on-LAN card
            if !device.online, let mac = device.macAddress {
                VStack(alignment: .leading, spacing: 10) {
                    HStack {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(s.wakeOnLan)
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundStyle(p.ink)
                            Text(mac)
                                .font(.system(size: 11.5, design: .monospaced))
                                .foregroundStyle(p.subtle)
                        }
                        Spacer()
                        Button {
                            store.wakeOfflineDevice(device)
                        } label: {
                            Label(s.wakeDevice, systemImage: "power")
                                .font(.system(size: 12.5, weight: .semibold))
                                .foregroundStyle(p.ctaText)
                                .padding(.horizontal, 12)
                                .frame(height: 30)
                                .background(p.ctaBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                        }
                        .buttonStyle(.hoverPrimary(shape: .roundedRect(7)))
                    }
                    if let fb = store.wolFeedback, fb.deviceId == device.deviceId {
                        HStack(spacing: 6) {
                            Image(systemName: "checkmark.circle.fill")
                                .foregroundStyle(p.online)
                            Text(fb.message)
                                .font(.system(size: 12))
                                .foregroundStyle(p.ink)
                        }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 7)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(p.surface, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    }
                }
                .padding(14)
                .background(p.inputBg, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).stroke(p.border, lineWidth: 1))
            }

            // Secondary actions
            HStack(spacing: 10) {
                if canConnect {
                    Button {
                        store.homeSection = .kvmSidecar
                        store.kvmSidecar.sidecarTargetId = device.deviceId
                    } label: {
                        Label(s.sidecarQuickBtn, systemImage: "rectangle.split.2x1")
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(p.muted)
                            .padding(.horizontal, 11)
                            .frame(height: 30)
                            .background(p.surface, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 7).stroke(p.border, lineWidth: 1))
                    }
                    .buttonStyle(.hoverSurface(shape: .roundedRect(7)))
                }
                Spacer()
                if !device.isShared {
                    let confirming = store.pendingRemoveDeviceId == device.deviceId
                    Button {
                        if confirming {
                            store.deleteDevice(device.deviceId)
                        } else {
                            store.pendingRemoveDeviceId = device.deviceId
                        }
                    } label: {
                        Text(confirming ? s.confirmRemove : s.remove)
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(confirming ? p.danger : p.muted)
                            .padding(.horizontal, 10)
                            .frame(height: 28)
                            .background(
                                RoundedRectangle(cornerRadius: 6, style: .continuous)
                                    .fill(confirming ? p.dangerBg : Color.clear)
                            )
                    }
                    .buttonStyle(.hoverDanger(shape: .roundedRect(6), showBorder: confirming))
                }
            }

            if canConnect || device.online {
                Divider().overlay(p.border)
                AdvancedStreamOptionsSection(store: store, palette: p)
            }
        }
        .frame(maxWidth: 640, alignment: .leading)
        .task(id: "\(device.deviceId)|\(device.online)|\(device.sharing)|\(device.hostAddress ?? "")") {
            if store.isLiveMode {
                store.ensurePreview(
                    key: device.deviceId,
                    hostAddress: device.hostAddress,
                    pairingCode: device.pairingCode,
                    force: false
                )
            }
        }
    }

    private var metaLine: String {
        var parts = [device.platform, device.hostAddress ?? "—"]
        if device.isThisDevice { parts.append(s.thisDevice) }
        if let owner = device.ownerName { parts.append("\(s.sharedByPrefix) \(owner)") }
        if let enc = device.encoderHint { parts.append(enc) }
        return parts.joined(separator: " · ")
    }
}

// MARK: - Connect View

public struct ConnectView: View {
    @Bindable public var store: AppStore
    public let palette: AppPalette
    public var selectedNearbyAddress: String? = nil

    @State private var isQrDropTargeted = false

    private var s: L10nStrings { store.strings }

    public var body: some View {
        let p = palette
        let nearby = selectedNearbyAddress.flatMap { addr in
            store.nearbyHosts.first { $0.address == addr }
        }

        VStack(alignment: .leading, spacing: 18) {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 8) {
                    if let nearby {
                        Image(systemName: osSymbolName(for: nearby.platform))
                            .font(.system(size: 17))
                            .foregroundStyle(p.muted)
                    }
                    Text(nearby?.hostName ?? s.titleConnectToDevice)
                        .font(.system(size: 20, weight: .semibold))
                        .foregroundStyle(p.ink)
                }
                if let nearby {
                    Text("\(nearby.platform) · \(nearby.address)")
                        .font(.system(size: 12, design: .monospaced))
                        .foregroundStyle(p.muted)
                }
            }

            VStack(alignment: .leading, spacing: 14) {
                labeledField(s.hostAddress, p: p) {
                    TextField("198.51.100.14:47821", text: $store.connectAddress)
                        .textFieldStyle(.plain)
                        .font(.system(size: 13, design: .monospaced))
                        .padding(.horizontal, 10)
                        .frame(height: 32)
                        .background(p.inputBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 7).stroke(p.border, lineWidth: 1))
                }

                labeledField(s.pairingCode, p: p) {
                    TextField(s.pairingCodePlaceholder, text: $store.connectCode)
                        .textFieldStyle(.plain)
                        .font(.system(size: 13, design: .monospaced))
                        .padding(.horizontal, 10)
                        .frame(height: 32)
                        .background(p.inputBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 7).stroke(p.border, lineWidth: 1))
                }

                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 8) {
                        Image(systemName: "qrcode.viewfinder")
                            .font(.system(size: 13.5, weight: .medium))
                            .foregroundStyle(isQrDropTargeted ? p.accent : p.muted)

                        Button {
                            store.pastePairingQrFromClipboard()
                        } label: {
                            Label(s.pasteQr, systemImage: "doc.on.clipboard")
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(p.ink)
                                .padding(.horizontal, 10)
                                .frame(height: 28)
                                .background(p.surface, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous).stroke(p.border, lineWidth: 1))
                        }
                        .buttonStyle(.hoverSurface(shape: .roundedRect(6)))

                        Button {
                            store.uploadPairingQrImageWithPanel()
                        } label: {
                            Label(s.uploadQrImage, systemImage: "photo.badge.plus")
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(p.ink)
                                .padding(.horizontal, 10)
                                .frame(height: 28)
                                .background(p.surface, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous).stroke(p.border, lineWidth: 1))
                        }
                        .buttonStyle(.hoverSurface(shape: .roundedRect(6)))

                        Spacer()
                    }

                    Text(s.qrDropHint)
                        .font(.system(size: 11.5))
                        .foregroundStyle(isQrDropTargeted ? p.accent : p.subtle)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .fill(isQrDropTargeted ? p.accent.opacity(0.08) : p.inputBg)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .stroke(
                            isQrDropTargeted ? p.accent : p.border,
                            style: StrokeStyle(lineWidth: isQrDropTargeted ? 1.5 : 1, dash: isQrDropTargeted ? [5, 3] : [])
                        )
                )
            }

            HStack(spacing: 10) {
                Button {
                    let nearbyOs: HostOS = if let plat = nearby?.platform.lowercased() {
                        plat.contains("win") ? .windows : (plat.contains("lin") ? .linux : .macos)
                    } else {
                        .macos
                    }
                    store.openNewSession(
                        title: nearby?.hostName ?? store.connectAddress,
                        address: store.connectAddress,
                        pairingCode: store.connectCode,
                        hostOs: nearbyOs
                    )
                } label: {
                    Text(s.connectBtn)
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(p.ctaText)
                        .padding(.horizontal, 16)
                        .frame(height: 32)
                        .background(p.ctaBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                }
                .buttonStyle(.hoverPrimary(shape: .roundedRect(7)))

                Button {
                    store.homeSection = .kvmSidecar
                } label: {
                    Text(s.sidecarQuickBtn)
                        .font(.system(size: 12.5, weight: .medium))
                        .foregroundStyle(p.muted)
                        .padding(.horizontal, 12)
                        .frame(height: 32)
                        .background(p.surface, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 7).stroke(p.border, lineWidth: 1))
                }
                .buttonStyle(.hoverSurface(shape: .roundedRect(7)))
            }

            Divider().overlay(p.border)

            AdvancedStreamOptionsSection(store: store, palette: p)
        }
        .frame(maxWidth: 520, alignment: .leading)
        .contentShape(Rectangle())
        .onDrop(of: [.fileURL, .image], isTargeted: $isQrDropTargeted) { providers in
            handleDroppedQrProviders(providers)
        }
    }

    private func handleDroppedQrProviders(_ providers: [NSItemProvider]) -> Bool {
        guard let provider = providers.first(where: {
            $0.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier)
                || $0.hasItemConformingToTypeIdentifier(UTType.image.identifier)
        }) else {
            return false
        }

        let storeRef = store
        if provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) {
            provider.loadItem(forTypeIdentifier: UTType.fileURL.identifier, options: nil) { item, _ in
                let resolvedUrl: URL? = if let url = item as? URL {
                    url
                } else if let data = item as? Data {
                    URL(dataRepresentation: data, relativeTo: nil)
                } else if let nsUrl = item as? NSURL {
                    nsUrl as URL
                } else {
                    nil
                }
                Task { @MainActor in
                    if let resolvedUrl {
                        storeRef.importPairingQr(from: resolvedUrl)
                    } else {
                        storeRef.applyDecodedPairingQr(.failure(.invalidImage))
                    }
                }
            }
            return true
        }

        if provider.hasItemConformingToTypeIdentifier(UTType.image.identifier) {
            provider.loadDataRepresentation(forTypeIdentifier: UTType.image.identifier) { data, _ in
                Task { @MainActor in
                    if let data, !data.isEmpty {
                        storeRef.importPairingQr(data: data)
                    } else {
                        storeRef.applyDecodedPairingQr(.failure(.invalidImage))
                    }
                }
            }
            return true
        }

        return false
    }
}

public struct AdvancedStreamOptionsSection: View {
    @Bindable public var store: AppStore
    public let palette: AppPalette

    private var s: L10nStrings { store.strings }

    public var body: some View {
        let p = palette
        VStack(alignment: .leading, spacing: 14) {
            Button {
                store.advancedOptionsOpen.toggle()
            } label: {
                HStack {
                    Text(s.advancedOptions)
                        .font(.system(size: 12.5, weight: .medium))
                        .foregroundStyle(store.advancedOptionsOpen ? p.ink : p.muted)
                    Image(systemName: store.advancedOptionsOpen ? "chevron.up" : "chevron.down")
                        .font(.system(size: 11))
                        .foregroundStyle(p.subtle)
                    Spacer()
                    if !store.advancedOptionsOpen {
                        Text("\(store.defaultResolution.label(s)) · \(store.defaultCodec.label) · \(store.defaultHdrEnabled ? "HDR" : "SDR")")
                            .font(.system(size: 11.5))
                            .foregroundStyle(p.subtle)
                    }
                }
                .padding(.horizontal, 6)
                .padding(.vertical, 5)
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.hoverGhost(shape: .roundedRect(6)))

            if store.advancedOptionsOpen {
                labeledField(s.displayResolution, p: p) {
                    Picker("", selection: $store.defaultResolution) {
                        ForEach(ViewerResolutionOption.allCases) { opt in
                            Text(opt.label(s)).tag(opt)
                        }
                    }
                    .labelsHidden()
                    .frame(maxWidth: 260, alignment: .leading)
                    Text(s.displayResolutionHint)
                        .font(.system(size: 11.5))
                        .foregroundStyle(p.subtle)
                }

                labeledField(s.codec, p: p) {
                    Picker("", selection: $store.defaultCodec) {
                        ForEach(CodecPreference.allCases) { codec in
                            Text(codec == .auto ? s.optAuto : codec.label).tag(codec)
                        }
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                }

                labeledField(s.dynamicRange, p: p) {
                    Picker("", selection: $store.defaultHdrEnabled) {
                        Text(s.optSdr).tag(false)
                        Text(s.optHdr10Bit).tag(true)
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                }

                labeledField(s.frameRate, p: p) {
                    let fpsChoices: [(String, Int?)] = [(s.optAuto, nil), ("60", 60), ("120", 120), ("144", 144), ("240", 240), ("360", 360)]
                    HStack(spacing: 4) {
                        ForEach(fpsChoices, id: \.0) { label, val in
                            segmentedPill(label, selected: store.defaultMaxFps == val, p: p) {
                                store.defaultMaxFps = val
                            }
                        }
                    }
                }

                labeledField(s.bitrate, p: p) {
                    let bitrateChoices: [(String, Int?)] = [(s.optAuto, nil), ("15M", 15), ("30M", 30), ("50M", 50), ("80M", 80), ("120M", 120)]
                    HStack(spacing: 4) {
                        ForEach(bitrateChoices, id: \.0) { label, val in
                            segmentedPill(label, selected: store.defaultBitrateMbps == val, p: p) {
                                store.defaultBitrateMbps = val
                            }
                        }
                    }
                }

                labeledField(s.framePacing, p: p) {
                    Picker("", selection: $store.defaultFramePacing) {
                        Text(s.lowLatency).tag(FramePacingMode.lowestLatency)
                        Text(s.balanced).tag(FramePacingMode.balanced)
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                }
            }
        }
    }
}

// MARK: - Share View

public struct ShareView: View {
    @Bindable public var store: AppStore
    public let palette: AppPalette

    private var s: L10nStrings { store.strings }

    public var body: some View {
        let p = palette
        VStack(alignment: .leading, spacing: 16) {
            VStack(alignment: .leading, spacing: 5) {
                HStack(spacing: 8) {
                    Text(s.titleShareThisDevice)
                        .font(.system(size: 20, weight: .semibold))
                        .foregroundStyle(p.ink)
                    if store.share.serviceManaged {
                        statusBadge(label: s.serviceManagedBadge, dotColor: p.online, p: p)
                    }
                }
                if store.share.serviceManaged {
                    Text(s.serviceReadyHint)
                        .font(.system(size: 12))
                        .foregroundStyle(p.muted)
                }
            }

            if store.share.isSharing {
                let qrImage = PairingQrCodec.generateQrImage(
                    address: store.share.invitationAddress,
                    code: store.share.invitationCode,
                    scale: 10
                )

                // Active Invitation Card
                VStack(alignment: .leading, spacing: 12) {
                    HStack {
                        HStack(spacing: 7) {
                            Circle().fill(p.online).frame(width: 8, height: 8)
                            Text(s.invitation)
                                .font(.system(size: 14, weight: .semibold))
                                .foregroundStyle(p.ink)
                        }
                        Spacer()
                        tagBadge(s.discoverableOnLan, p: p)
                    }

                    HStack(alignment: .top, spacing: 14) {
                        VStack(alignment: .leading, spacing: 12) {
                            HStack(spacing: 12) {
                                VStack(alignment: .leading, spacing: 3) {
                                    Text(s.hostAddress).font(.system(size: 11)).foregroundStyle(p.subtle)
                                    Text(store.share.invitationAddress)
                                        .font(.system(size: 13.5, weight: .semibold, design: .monospaced))
                                        .foregroundStyle(p.ink)
                                }
                                Spacer()
                                Button {
                                    store.copyToClipboard(store.share.invitationAddress, feedback: s.addressCopied)
                                } label: {
                                    Label(s.copy, systemImage: "doc.on.doc")
                                        .font(.system(size: 12, weight: .medium))
                                        .foregroundStyle(p.ink)
                                        .padding(.horizontal, 10)
                                        .frame(height: 28)
                                        .background(p.surface, in: RoundedRectangle(cornerRadius: 6))
                                }
                                .buttonStyle(.hoverSurface(shape: .roundedRect(6)))
                            }

                            Divider().overlay(p.border)

                            HStack(spacing: 8) {
                                VStack(alignment: .leading, spacing: 3) {
                                    Text(s.pairingCode).font(.system(size: 11)).foregroundStyle(p.subtle)
                                    Text(store.share.revealCode ? store.share.invitationCode : "••••-••••-••••")
                                        .font(.system(size: 14, weight: .semibold, design: .monospaced))
                                        .foregroundStyle(p.ink)
                                }
                                Spacer()
                                Button {
                                    store.share.revealCode.toggle()
                                } label: {
                                    Text(store.share.revealCode ? s.hide : s.show)
                                        .font(.system(size: 12, weight: .medium))
                                        .foregroundStyle(p.muted)
                                        .padding(.horizontal, 8)
                                        .frame(height: 28)
                                }
                                .buttonStyle(.hoverGhost(shape: .roundedRect(6)))

                                Button {
                                    store.rotateSharingPairingCode()
                                } label: {
                                    Image(systemName: "arrow.clockwise")
                                        .font(.system(size: 11.5, weight: .medium))
                                        .foregroundStyle(p.muted)
                                        .frame(width: 28, height: 28)
                                        .background(p.surface, in: RoundedRectangle(cornerRadius: 6))
                                }
                                .buttonStyle(.hoverSurface(shape: .roundedRect(6)))
                                .help(s.rotatePairingCode)

                                Button {
                                    store.copyToClipboard(store.share.invitationCode, feedback: s.pairingCodeCopied)
                                } label: {
                                    Text(s.copy)
                                        .font(.system(size: 12, weight: .medium))
                                        .foregroundStyle(p.ink)
                                        .padding(.horizontal, 10)
                                        .frame(height: 28)
                                        .background(p.surface, in: RoundedRectangle(cornerRadius: 6))
                                }
                                .buttonStyle(.hoverSurface(shape: .roundedRect(6)))
                            }

                            HStack {
                                Button {
                                    store.toggleShare()
                                } label: {
                                    Text(s.stopSharing)
                                        .font(.system(size: 12.5, weight: .semibold))
                                        .foregroundStyle(p.danger)
                                        .padding(.horizontal, 12)
                                        .frame(height: 30)
                                        .background(p.dangerBg, in: RoundedRectangle(cornerRadius: 7))
                                        .overlay(RoundedRectangle(cornerRadius: 7).stroke(p.dangerBorder, lineWidth: 1))
                                }
                                .buttonStyle(.hoverDanger(shape: .roundedRect(7)))
                                Spacer()
                            }
                        }

                        if let qrImage {
                            VStack(spacing: 8) {
                                Image(nsImage: qrImage)
                                    .interpolation(.none)
                                    .resizable()
                                    .aspectRatio(1, contentMode: .fit)
                                    .frame(width: 120, height: 120)
                                    .padding(4)
                                    .background(Color.white, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                                    .overlay(
                                        RoundedRectangle(cornerRadius: 9, style: .continuous)
                                            .stroke(p.border, lineWidth: 1)
                                    )
                                    .accessibilityLabel(s.pairingQrTitle)

                                Button {
                                    store.copyPairingQrToClipboard()
                                } label: {
                                    Label(s.copyQr, systemImage: "qrcode")
                                        .font(.system(size: 11.5, weight: .medium))
                                        .foregroundStyle(p.ink)
                                        .frame(width: 128, height: 28)
                                        .background(p.surface, in: RoundedRectangle(cornerRadius: 6))
                                        .overlay(RoundedRectangle(cornerRadius: 6).stroke(p.border, lineWidth: 1))
                                }
                                .buttonStyle(.hoverSurface(shape: .roundedRect(6)))
                            }
                        }
                    }

                    if qrImage != nil {
                        Text(s.pairingQrHint)
                            .font(.system(size: 11))
                            .foregroundStyle(p.subtle)
                    }
                }
                .padding(14)
                .background(p.inputBg, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).stroke(p.border, lineWidth: 1))
            }

            // Network & Display config
            HStack(spacing: 12) {
                labeledField(s.localOrVpnIp, p: p) {
                    Picker("", selection: $store.share.selectedIp) {
                        ForEach(store.share.availableIps, id: \.self) { ip in
                            Text(ip).tag(ip)
                        }
                    }
                    .labelsHidden()
                }
                labeledField(s.port, p: p) {
                    TextField("47821", text: $store.share.port)
                        .textFieldStyle(.plain)
                        .font(.system(size: 13, design: .monospaced))
                        .padding(.horizontal, 10)
                        .frame(width: 90, height: 30)
                        .background(p.inputBg, in: RoundedRectangle(cornerRadius: 7))
                        .overlay(RoundedRectangle(cornerRadius: 7).stroke(p.border, lineWidth: 1))
                }
            }

            labeledField(s.display, p: p) {
                Picker("", selection: $store.share.selectedDisplayId) {
                    ForEach(store.share.availableDisplays) { disp in
                        Text("\(disp.label) · \(disp.width) × \(disp.height)").tag(disp.id)
                    }
                }
                .labelsHidden()
            }

            Toggle(isOn: $store.share.viewOnly) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(s.viewOnly).font(.system(size: 13, weight: .medium)).foregroundStyle(p.ink)
                    Text(s.viewOnlyHint).font(.system(size: 11.5)).foregroundStyle(p.subtle)
                }
            }
            .toggleStyle(.checkbox)

            Toggle(isOn: $store.share.privacyScreen) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(s.privacyScreen).font(.system(size: 13, weight: .medium)).foregroundStyle(p.ink)
                    Text(s.privacyScreenHint).font(.system(size: 11.5)).foregroundStyle(p.subtle)
                }
            }
            .toggleStyle(.checkbox)

            if !store.share.viewOnly {
                labeledField(s.multiControlMode, p: p) {
                    Picker("", selection: $store.share.controlMode) {
                        Text(s.controlCollaborative).tag(HostControlMode.collaborative)
                        Text(s.controlSingle).tag(HostControlMode.singleController)
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                    Text(s.controlModeHint).font(.system(size: 11.5)).foregroundStyle(p.subtle)
                }
            }

            if !store.share.isSharing {
                Button {
                    store.toggleShare()
                } label: {
                    Text(s.startSharing)
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(p.ctaText)
                        .padding(.horizontal, 16)
                        .frame(height: 32)
                        .background(p.ctaBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                }
                .buttonStyle(.hoverPrimary(shape: .roundedRect(7)))
            }

            // Unattended Background Service Card
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text(s.serviceTitle)
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(p.ink)
                    Spacer()
                    statusBadge(
                        label: store.share.serviceStatus == .running ? s.serviceRunning : s.serviceInstalled,
                        dotColor: store.share.serviceStatus == .running ? p.online : p.subtle,
                        p: p
                    )
                }
                Text(s.serviceHintMacos)
                    .font(.system(size: 11.5))
                    .foregroundStyle(p.muted)
                HStack(spacing: 8) {
                    Button {} label: {
                        Text(store.share.serviceStatus == .notInstalled ? s.serviceInstall : s.serviceUpdate)
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(p.ink)
                            .padding(.horizontal, 11)
                            .frame(height: 28)
                            .background(p.surface, in: RoundedRectangle(cornerRadius: 6))
                            .overlay(RoundedRectangle(cornerRadius: 6).stroke(p.border, lineWidth: 1))
                    }
                    .buttonStyle(.hoverSurface(shape: .roundedRect(6)))

                    if store.share.serviceStatus != .notInstalled {
                        Button {} label: {
                            Text(s.serviceUninstall)
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(p.danger)
                                .padding(.horizontal, 10)
                                .frame(height: 28)
                        }
                        .buttonStyle(.hoverDanger(shape: .roundedRect(6), showBorder: false))
                    }
                }
            }
            .padding(14)
            .background(p.inputBg, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).stroke(p.border, lineWidth: 1))
        }
        .frame(maxWidth: 540, alignment: .leading)
    }
}

// MARK: - Account Auth View

public struct AuthView: View {
    @Bindable public var store: AppStore
    public let palette: AppPalette
    private var s: L10nStrings { store.strings }

    public var body: some View {
        let p = palette
        VStack(alignment: .leading, spacing: 16) {
            VStack(alignment: .leading, spacing: 4) {
                Text(store.authRegisterMode ? s.titleCreateAccount : s.titleSignInRemoters)
                    .font(.system(size: 20, weight: .semibold))
                    .foregroundStyle(p.ink)
                Text(s.authSubtitle)
                    .font(.system(size: 12.5))
                    .foregroundStyle(p.muted)
            }

            Picker("", selection: $store.authRegisterMode) {
                Text(s.signIn).tag(false)
                Text(s.newAccount).tag(true)
            }
            .pickerStyle(.segmented)
            .labelsHidden()

            labeledField(s.serverUrl, p: p) {
                styledTextField("https://tower.example.invalid", text: $store.authServerUrl, mono: true, p: p)
            }
            labeledField(s.username, p: p) {
                styledTextField("alex", text: $store.authUsername, mono: false, p: p)
            }
            if store.authRegisterMode {
                labeledField(s.displayName, p: p) {
                    styledTextField("Alex Chen", text: $store.authDisplayName, mono: false, p: p)
                }
            }
            labeledField(s.password, p: p) {
                SecureField("••••••••", text: $store.authPassword)
                    .textFieldStyle(.plain)
                    .padding(.horizontal, 10)
                    .frame(height: 32)
                    .background(p.inputBg, in: RoundedRectangle(cornerRadius: 7))
                    .overlay(RoundedRectangle(cornerRadius: 7).stroke(p.border, lineWidth: 1))
            }
            if store.authRegisterMode {
                labeledField(s.inviteCode, p: p) {
                    styledTextField(s.inviteCodePlaceholder, text: $store.authInviteCode, mono: true, p: p)
                }
            }
            if !store.authRegisterMode {
                labeledField(s.totpCode, p: p) {
                    styledTextField(s.totpPlaceholder, text: $store.authTotpCode, mono: true, p: p)
                }
            }

            if let err = store.authError, !err.isEmpty {
                HStack(spacing: 8) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .foregroundStyle(p.danger)
                    Text(err)
                        .font(.system(size: 12))
                        .foregroundStyle(p.danger)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(p.dangerBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).stroke(p.dangerBorder, lineWidth: 1))
            }

            Button {
                store.submitAuth()
            } label: {
                HStack(spacing: 6) {
                    if store.authBusy {
                        ProgressView()
                            .controlSize(.small)
                    }
                    Text(store.authRegisterMode ? s.createAccount : s.signIn)
                        .font(.system(size: 13, weight: .semibold))
                }
                .foregroundStyle(p.ctaText)
                .padding(.horizontal, 16)
                .frame(height: 32)
                .background(p.ctaBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
            }
            .buttonStyle(.hoverPrimary(shape: .roundedRect(7)))
            .disabled(store.authBusy)
        }
        .frame(maxWidth: 420, alignment: .leading)
    }
}

// MARK: - Settings View

public struct SettingsView: View {
    @Bindable public var store: AppStore
    public let palette: AppPalette
    private var s: L10nStrings { store.strings }

    public var body: some View {
        let p = palette
        VStack(alignment: .leading, spacing: 20) {
            Text(s.titleSettings)
                .font(.system(size: 20, weight: .semibold))
                .foregroundStyle(p.ink)

            settingsCard(title: s.settingsAppearance, p: p) {
                HStack {
                    Text(s.settingsAppearance)
                        .font(.system(size: 13))
                        .foregroundStyle(p.ink)
                    Spacer()
                    Picker("", selection: Binding(
                        get: { store.themePreference },
                        set: { store.setTheme($0) }
                    )) {
                        Text(s.settingsSystem).tag(ThemePreference.system)
                        Text(s.settingsLight).tag(ThemePreference.light)
                        Text(s.settingsDark).tag(ThemePreference.dark)
                    }
                    .pickerStyle(.segmented)
                    .frame(width: 240)
                }

                Divider().overlay(p.border)

                HStack {
                    Text(s.language)
                        .font(.system(size: 13))
                        .foregroundStyle(p.ink)
                    Spacer()
                    Picker("", selection: Binding(
                        get: { store.locale },
                        set: { store.setLocale($0) }
                    )) {
                        ForEach(AppLocale.allCases) { loc in
                            Text(loc.nativeName).tag(loc)
                        }
                    }
                    .frame(width: 160)
                }
            }

            settingsCard(title: s.settingsInputTitle, p: p) {
                Toggle(isOn: $store.swapCmdCtrlForNonMac) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(s.settingsCmdCtrlRemap)
                            .font(.system(size: 13, weight: .medium))
                            .foregroundStyle(p.ink)
                        Text(s.settingsCmdCtrlRemapHint)
                            .font(.system(size: 11.5))
                            .foregroundStyle(p.subtle)
                    }
                }
                .toggleStyle(.checkbox)
            }

            settingsCard(title: s.settingsColorTitle, p: p) {
                HStack(alignment: .top, spacing: 10) {
                    Image(systemName: "sparkles.tv")
                        .font(.system(size: 15))
                        .foregroundStyle(p.accent)
                    VStack(alignment: .leading, spacing: 4) {
                        Text("AVSampleBufferDisplayLayer · Zero-Copy IOSurface")
                            .font(.system(size: 12.5, weight: .semibold, design: .monospaced))
                            .foregroundStyle(p.ink)
                        Text(s.settingsXdrColorHint)
                            .font(.system(size: 11.5))
                            .foregroundStyle(p.muted)
                    }
                }
            }
        }
        .frame(maxWidth: 560, alignment: .leading)
    }

    private func settingsCard<Content: View>(title: String, p: AppPalette, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(title)
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(p.muted)
            VStack(alignment: .leading, spacing: 12) {
                content()
            }
            .padding(14)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(p.inputBg, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).stroke(p.border, lineWidth: 1))
        }
    }
}

// MARK: - Shared UI Helpers

func labeledField<Content: View>(_ title: String, p: AppPalette, @ViewBuilder content: () -> Content) -> some View {
    VStack(alignment: .leading, spacing: 5) {
        Text(title)
            .font(.system(size: 12, weight: .medium))
            .foregroundStyle(p.muted)
        content()
    }
}

func styledTextField(_ placeholder: String, text: Binding<String>, mono: Bool, p: AppPalette) -> some View {
    TextField(placeholder, text: text)
        .textFieldStyle(.plain)
        .font(mono ? .system(size: 13, design: .monospaced) : .system(size: 13))
        .padding(.horizontal, 10)
        .frame(height: 32)
        .background(p.inputBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 7).stroke(p.border, lineWidth: 1))
}

func statusBadge(label: String, dotColor: Color, p: AppPalette) -> some View {
    HStack(spacing: 5) {
        Circle().fill(dotColor).frame(width: 6, height: 6)
        Text(label)
            .font(.system(size: 11, weight: .medium))
            .foregroundStyle(p.ink)
    }
    .padding(.horizontal, 8)
    .frame(height: 22)
    .background(p.surface, in: Capsule())
    .overlay(Capsule().stroke(p.border, lineWidth: 1))
}

func tagBadge(_ label: String, p: AppPalette) -> some View {
    Text(label)
        .font(.system(size: 11, weight: .medium))
        .foregroundStyle(p.muted)
        .padding(.horizontal, 8)
        .frame(height: 22)
        .background(p.surface, in: Capsule())
        .overlay(Capsule().stroke(p.border, lineWidth: 1))
}

@MainActor
func segmentedPill(_ label: String, selected: Bool, p: AppPalette, action: @escaping () -> Void) -> some View {
    Button(action: action) {
        Text(label)
            .font(.system(size: 11.5, weight: selected ? .semibold : .medium))
            .foregroundStyle(selected ? p.ink : p.muted)
            .padding(.horizontal, 10)
            .frame(height: 26)
            .background(
                RoundedRectangle(cornerRadius: 6, style: .continuous)
                    .fill(selected ? p.surfaceActive : p.surface.opacity(0.6))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 6, style: .continuous)
                    .stroke(selected ? p.border : Color.clear, lineWidth: 1)
            )
    }
    .buttonStyle(.hoverSurface(shape: .roundedRect(6)))
}
