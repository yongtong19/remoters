import SwiftUI

public struct KvmSidecarView: View {
    @Bindable public var store: AppStore
    public let palette: AppPalette

    private var s: L10nStrings { store.strings }

    public var body: some View {
        let p = palette
        let onlineTargets = store.devices.filter { $0.online && $0.sharing }

        VStack(alignment: .leading, spacing: 18) {
            VStack(alignment: .leading, spacing: 4) {
                Text(s.kvmSidecarTitle)
                    .font(.system(size: 20, weight: .semibold))
                    .foregroundStyle(p.ink)
                Text(s.kvmSidecarSubtitle)
                    .font(.system(size: 12.5))
                    .foregroundStyle(p.muted)
            }

            // Wireless Display (Sidecar) Card
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    Label(s.sidecarSectionTitle, systemImage: "rectangle.split.2x1")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(p.ink)
                    Spacer()
                    statusBadge(
                        label: store.kvmSidecar.sidecarActive ? s.sidecarStatusActive : s.sidecarStatusReady,
                        dotColor: store.kvmSidecar.sidecarActive ? p.online : p.subtle,
                        p: p
                    )
                }

                // Target device selector
                VStack(alignment: .leading, spacing: 6) {
                    Text(s.sidecarTargetDevice)
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundStyle(p.muted)

                    if onlineTargets.isEmpty {
                        Text(s.sidecarNoTargetDevices)
                            .font(.system(size: 12))
                            .foregroundStyle(p.subtle)
                            .padding(10)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(p.surface, in: RoundedRectangle(cornerRadius: 8))
                    } else {
                        HStack(spacing: 8) {
                            ForEach(onlineTargets) { dev in
                                let selected = store.kvmSidecar.sidecarTargetId == dev.deviceId
                                Button {
                                    store.kvmSidecar.sidecarTargetId = dev.deviceId
                                } label: {
                                    HStack(spacing: 7) {
                                        Image(systemName: osSymbolName(for: dev.platform))
                                            .font(.system(size: 12))
                                            .foregroundStyle(selected ? p.ink : p.muted)
                                        VStack(alignment: .leading, spacing: 1) {
                                            Text(dev.name)
                                                .font(.system(size: 12, weight: .semibold))
                                                .foregroundStyle(p.ink)
                                                .lineLimit(1)
                                            Text(dev.hostAddress ?? "")
                                                .font(.system(size: 10, design: .monospaced))
                                                .foregroundStyle(p.subtle)
                                                .lineLimit(1)
                                        }
                                        Spacer(minLength: 4)
                                        Circle().fill(p.online).frame(width: 6, height: 6)
                                    }
                                    .padding(.horizontal, 10)
                                    .padding(.vertical, 8)
                                    .background(
                                        RoundedRectangle(cornerRadius: 8, style: .continuous)
                                            .fill(selected ? p.surfaceActive : p.surface)
                                    )
                                    .overlay(
                                        RoundedRectangle(cornerRadius: 8, style: .continuous)
                                            .stroke(selected ? p.accent : p.border, lineWidth: selected ? 1.5 : 1)
                                    )
                                }
                                .buttonStyle(.hoverSurface(shape: .roundedRect(8)))
                            }
                        }
                    }
                }

                // Placement & Resolution
                HStack(spacing: 14) {
                    VStack(alignment: .leading, spacing: 5) {
                        Text(s.sidecarPlacement)
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(p.muted)
                        HStack(spacing: 4) {
                            ForEach([ScreenEdge.left, .right, .top, .bottom]) { edge in
                                segmentedPill(edgeLabel(edge), selected: store.kvmSidecar.sidecarPlacement == edge, p: p) {
                                    store.kvmSidecar.sidecarPlacement = edge
                                }
                            }
                        }
                    }

                    VStack(alignment: .leading, spacing: 5) {
                        Text(s.sidecarResolutionScale)
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(p.muted)
                        HStack(spacing: 4) {
                            ForEach(SidecarResolutionMode.allCases) { mode in
                                let label = switch mode {
                                case .matchLocal: s.matchThisDisplay
                                case .fhd1080p: "1080p"
                                case .qhd1440p: "1440p"
                                case .uhd4k: "4K"
                                }
                                segmentedPill(label, selected: store.kvmSidecar.sidecarResolution == mode, p: p) {
                                    store.kvmSidecar.sidecarResolution = mode
                                }
                            }
                        }
                    }
                }

                HStack {
                    Button {
                        store.kvmSidecar.sidecarActive.toggle()
                    } label: {
                        Label(s.sidecarExtendBtn, systemImage: "display.2")
                            .font(.system(size: 12.5, weight: .semibold))
                            .foregroundStyle(p.ctaText)
                            .padding(.horizontal, 14)
                            .frame(height: 32)
                            .background(p.ctaBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    }
                    .buttonStyle(.hoverPrimary(shape: .roundedRect(7)))

                    Spacer()
                    Text(store.kvmSidecar.sidecarResolution.summary(s))
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(p.subtle)
                }

                Text(s.sidecarTeardownHint)
                    .font(.system(size: 11.5))
                    .foregroundStyle(p.subtle)
            }
            .padding(16)
            .background(p.inputBg, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 11, style: .continuous).stroke(p.border, lineWidth: 1))

            // Soft KVM Screen-Edge Topology Card
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(s.kvmSectionTitle)
                            .font(.system(size: 14, weight: .semibold))
                            .foregroundStyle(p.ink)
                        Text(s.kvmZeroVideoBadge)
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(p.subtle)
                    }
                    Spacer()
                    Toggle(s.kvmEnableToggle, isOn: Binding(
                        get: { store.kvmSidecar.kvmEnabled },
                        set: {
                            store.kvmSidecar.kvmEnabled = $0
                            store.bridge.setKvmEnabled($0)
                        }
                    ))
                    .toggleStyle(.switch)
                    .labelsHidden()
                    statusBadge(
                        label: store.kvmSidecar.kvmEnabled ? s.kvmStatusOn : s.kvmStatusOff,
                        dotColor: store.kvmSidecar.kvmEnabled ? p.online : p.subtle,
                        p: p
                    )
                }

                // 3x3 Spatial Screen-Edge Topology Map
                VStack(spacing: 8) {
                    HStack {
                        Spacer()
                        edgeSlot(.top, p: p)
                        Spacer()
                    }
                    HStack(spacing: 10) {
                        edgeSlot(.left, p: p)
                        // Center: This Computer
                        VStack(spacing: 4) {
                            Image(systemName: "laptopcomputer")
                                .font(.system(size: 18, weight: .medium))
                                .foregroundStyle(p.ink)
                            Text(s.kvmThisComputer)
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundStyle(p.ink)
                            Text(s.kvmLocalBadge)
                                .font(.system(size: 10, design: .monospaced))
                                .foregroundStyle(p.accent)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2)
                                .background(p.accent.opacity(0.14), in: Capsule())
                        }
                        .frame(width: 176, height: 84)
                        .background(p.canvas, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).stroke(p.accent, lineWidth: 1.5))

                        edgeSlot(.right, p: p)
                    }
                    HStack {
                        Spacer()
                        edgeSlot(.bottom, p: p)
                        Spacer()
                    }
                }
                .padding(.vertical, 6)
                .frame(maxWidth: .infinity)

                Divider().overlay(p.border)

                HStack(spacing: 20) {
                    Toggle(isOn: $store.kvmSidecar.edgeLockEnabled) {
                        VStack(alignment: .leading, spacing: 1) {
                            Text(s.kvmEdgeLockMac).font(.system(size: 12.5, weight: .medium)).foregroundStyle(p.ink)
                            Text(s.kvmEdgeLockHint).font(.system(size: 11)).foregroundStyle(p.subtle)
                        }
                    }
                    .toggleStyle(.checkbox)

                    Toggle(isOn: $store.kvmSidecar.fullscreenGuard) {
                        VStack(alignment: .leading, spacing: 1) {
                            Text(s.kvmFullscreenGuard).font(.system(size: 12.5, weight: .medium)).foregroundStyle(p.ink)
                            Text(s.kvmFullscreenGuardHint).font(.system(size: 11)).foregroundStyle(p.subtle)
                        }
                    }
                    .toggleStyle(.checkbox)
                }
            }
            .padding(16)
            .background(p.inputBg, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 11, style: .continuous).stroke(p.border, lineWidth: 1))
        }
        .frame(maxWidth: 680, alignment: .leading)
    }

    private func edgeLabel(_ edge: ScreenEdge) -> String {
        switch edge {
        case .left: return s.edgeLeft
        case .right: return s.edgeRight
        case .top: return s.edgeTop
        case .bottom: return s.edgeBottom
        }
    }

    private func edgeSlot(_ edge: ScreenEdge, p: AppPalette) -> some View {
        let assigned = store.kvmSidecar.edges[edge]
        return ZStack {
            VStack(spacing: 3) {
                Text(edgeLabel(edge))
                    .font(.system(size: 10.5, weight: .medium))
                    .foregroundStyle(p.subtle)
                if let assigned {
                    HStack(spacing: 5) {
                        Circle().fill(p.online).frame(width: 6, height: 6)
                        Text(assigned.peerLabel)
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(p.ink)
                            .lineLimit(1)
                    }
                    Text(assigned.peerAddress)
                        .font(.system(size: 9.5, design: .monospaced))
                        .foregroundStyle(p.subtle)
                        .lineLimit(1)
                } else {
                    Text(s.kvmAssignSlot)
                        .font(.system(size: 11.5))
                        .foregroundStyle(p.muted)
                }
            }
            .frame(width: 158, height: 64)
            .background(
                RoundedRectangle(cornerRadius: 9, style: .continuous)
                    .fill(assigned != nil ? p.surfaceActive : p.surface.opacity(0.65))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 9, style: .continuous)
                    .stroke(
                        assigned != nil ? p.border : p.border.opacity(0.8),
                        style: StrokeStyle(lineWidth: 1, dash: assigned == nil ? [4, 3] : [])
                    )
            )

            Menu {
                ForEach(store.devices.filter(\.online)) { dev in
                    Button(dev.name) {
                        store.kvmSidecar.edges[edge] = KvmPeerEdgeConfig(
                            peerId: dev.deviceId,
                            peerLabel: dev.name,
                            peerAddress: dev.hostAddress ?? "",
                            edge: edge,
                            enabled: true
                        )
                    }
                }
                if assigned != nil {
                    Divider()
                    Button(s.kvmClearSlot, role: .destructive) {
                        store.kvmSidecar.edges.removeValue(forKey: edge)
                    }
                }
            } label: {
                Color.clear
            }
            .menuStyle(.borderlessButton)
            .menuIndicator(.hidden)
            .frame(width: 158, height: 64)
        }
        .frame(width: 158, height: 64)
        .hoverHighlight(shape: .roundedRect(9), active: assigned != nil)
    }
}
