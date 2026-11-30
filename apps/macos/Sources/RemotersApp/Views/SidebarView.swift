import SwiftUI

public struct SidebarView: View {
    @Bindable public var store: AppStore
    public let palette: AppPalette

    private var s: L10nStrings { store.strings }

    public var body: some View {
        let p = palette
        let owned = store.devices.filter { !$0.isShared }
        let shared = store.devices.filter { $0.isShared }
        let onlineCount = store.devices.filter(\.online).count

        VStack(spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    // My devices section
                    VStack(alignment: .leading, spacing: 3) {
                        HStack {
                            HStack(spacing: 6) {
                                Text(s.myDevices)
                                    .font(.system(size: 11, weight: .medium))
                                    .foregroundStyle(p.subtle)
                                if store.user != nil && !store.devices.isEmpty {
                                    Text("\(onlineCount)/\(store.devices.count)")
                                        .font(.system(size: 10, design: .monospaced))
                                        .foregroundStyle(p.subtle)
                                }
                            }
                            Spacer()
                            if store.user != nil {
                                Button {
                                    store.refreshDevicesAndDiscovery()
                                } label: {
                                    Image(systemName: "arrow.clockwise")
                                        .font(.system(size: 11))
                                        .foregroundStyle(p.subtle)
                                        .frame(width: 22, height: 22)
                                }
                                .buttonStyle(.hoverGhost(shape: .roundedRect(5)))
                                .help(s.refreshMyDevices)
                            }
                        }
                        .padding(.horizontal, 10)
                        .padding(.bottom, 2)

                        if store.user == nil {
                            sidebarNavRow(
                                icon: "person.crop.circle",
                                title: s.signInToSync,
                                selected: store.homeSection == .auth,
                                p: p
                            ) {
                                store.homeSection = .auth
                            }
                        } else if store.devices.isEmpty {
                            Text(s.noDevicesSynced)
                                .font(.system(size: 12))
                                .foregroundStyle(p.subtle)
                                .padding(.horizontal, 10)
                                .padding(.vertical, 6)
                        } else {
                            ForEach(owned) { device in
                                deviceRow(device, p: p)
                            }
                            if !shared.isEmpty {
                                Text(s.sharedDevices)
                                    .font(.system(size: 10.5, weight: .medium))
                                    .foregroundStyle(p.subtle)
                                    .padding(.horizontal, 10)
                                    .padding(.top, 6)
                                    .padding(.bottom, 1)
                                ForEach(shared) { device in
                                    deviceRow(device, p: p)
                                }
                            }
                        }
                    }

                    // Nearby devices section
                    VStack(alignment: .leading, spacing: 3) {
                        HStack {
                            Text(s.nearbyDevices)
                                .font(.system(size: 11, weight: .medium))
                                .foregroundStyle(p.subtle)
                            Spacer()
                            Text(s.lanVpnChip)
                                .font(.system(size: 10, design: .monospaced))
                                .foregroundStyle(p.subtle)
                        }
                        .padding(.horizontal, 10)
                        .padding(.bottom, 2)

                        if store.nearbyHosts.isEmpty {
                            Text(s.noNearbyDevices)
                                .font(.system(size: 12))
                                .foregroundStyle(p.subtle)
                                .padding(.horizontal, 10)
                                .padding(.vertical, 4)
                        } else {
                            ForEach(store.nearbyHosts) { host in
                                let selected = store.homeSection == .nearby(host.address)
                                Button {
                                    store.connectAddress = host.address
                                    store.homeSection = .nearby(host.address)
                                } label: {
                                    HStack(spacing: 8) {
                                        Image(systemName: osSymbolName(for: host.platform))
                                            .font(.system(size: 12))
                                            .foregroundStyle(selected ? p.ink : p.muted)
                                            .frame(width: 16)
                                        VStack(alignment: .leading, spacing: 1) {
                                            Text(host.hostName)
                                                .font(.system(size: 12.5, weight: selected ? .semibold : .medium))
                                                .foregroundStyle(selected ? p.ink : p.muted)
                                                .lineLimit(1)
                                            Text(host.address)
                                                .font(.system(size: 10.5, design: .monospaced))
                                                .foregroundStyle(p.subtle)
                                                .lineLimit(1)
                                        }
                                        Spacer(minLength: 4)
                                        Circle().fill(p.online).frame(width: 6.5, height: 6.5)
                                    }
                                    .padding(.horizontal, 10)
                                    .padding(.vertical, 6)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .background(
                                        RoundedRectangle(cornerRadius: 7, style: .continuous)
                                            .fill(selected ? p.surfaceActive : Color.clear)
                                    )
                                    .contentShape(Rectangle())
                                }
                                .buttonStyle(.hoverGhost(shape: .roundedRect(7)))
                            }
                        }
                    }

                    // Remote navigation section
                    VStack(alignment: .leading, spacing: 3) {
                        Text(s.remoteSection)
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(p.subtle)
                            .padding(.horizontal, 10)
                            .padding(.bottom, 2)

                        sidebarNavRow(
                            icon: "arrow.up.right.square",
                            title: s.navConnect,
                            selected: store.homeSection == .connect,
                            p: p
                        ) {
                            store.homeSection = .connect
                        }
                        sidebarNavRow(
                            icon: "display",
                            title: s.navShare,
                            selected: store.homeSection == .share,
                            trailingDot: store.share.isSharing ? p.online : nil,
                            p: p
                        ) {
                            store.homeSection = .share
                        }
                        sidebarNavRow(
                            icon: "rectangle.split.2x1",
                            title: s.navKvmSidecar,
                            selected: store.homeSection == .kvmSidecar,
                            trailingDot: store.kvmSidecar.kvmEnabled ? p.accent : nil,
                            p: p
                        ) {
                            store.homeSection = .kvmSidecar
                        }
                        sidebarNavRow(
                            icon: "gearshape",
                            title: s.navSettings,
                            selected: store.homeSection == .settings,
                            p: p
                        ) {
                            store.homeSection = .settings
                        }
                    }
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 12)
            }

            Divider().overlay(p.border)

            // Account footer
            HStack(spacing: 8) {
                if let user = store.user {
                    Circle()
                        .fill(p.surfaceActive)
                        .frame(width: 26, height: 26)
                        .overlay(
                            Text(String(user.label.prefix(1)).uppercased())
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(p.ink)
                        )
                    VStack(alignment: .leading, spacing: 1) {
                        Text(user.label)
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(p.ink)
                            .lineLimit(1)
                        Text("@\(user.username)")
                            .font(.system(size: 10.5, design: .monospaced))
                            .foregroundStyle(p.subtle)
                            .lineLimit(1)
                    }
                    Spacer(minLength: 4)
                    Button {
                        store.signOut()
                    } label: {
                        Image(systemName: "rectangle.portrait.and.arrow.right")
                            .font(.system(size: 12))
                            .foregroundStyle(p.muted)
                            .frame(width: 26, height: 26)
                    }
                    .buttonStyle(.hoverGhost(shape: .roundedRect(6)))
                    .help(s.signOut)
                } else {
                    Button {
                        store.homeSection = .auth
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: "person.crop.circle")
                            Text(s.signIn)
                                .font(.system(size: 12.5, weight: .medium))
                            Spacer()
                        }
                        .foregroundStyle(p.ink)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 6)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.hoverGhost(shape: .roundedRect(7)))
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 10)
        }
        .background(
            ZStack {
                VisualEffectBlur(material: .sidebar, blendingMode: .behindWindow)
                p.sidebar.opacity(0.65)
            }
        )
    }

    private func deviceRow(_ device: DeviceRecord, p: AppPalette) -> some View {
        let selected = store.homeSection == .device(device.deviceId)
        return Button {
            store.homeSection = .device(device.deviceId)
        } label: {
            HStack(spacing: 8) {
                Image(systemName: osSymbolName(for: device.platform))
                    .font(.system(size: 12.5))
                    .foregroundStyle(selected ? p.ink : (device.online ? p.muted : p.subtle))
                    .frame(width: 16)

                VStack(alignment: .leading, spacing: 1) {
                    Text(device.name)
                        .font(.system(size: 12.5, weight: selected ? .semibold : .medium))
                        .foregroundStyle(selected ? p.ink : (device.online ? p.ink.opacity(0.9) : p.subtle))
                        .lineLimit(1)
                    if let sub = deviceSubtitle(device) {
                        Text(sub)
                            .font(.system(size: 10.5))
                            .foregroundStyle(p.subtle)
                            .lineLimit(1)
                    }
                }
                Spacer(minLength: 4)

                // Status dot: filled green = online+sharing, hollow green = online, muted = offline
                if device.online && device.sharing {
                    Circle().fill(p.online).frame(width: 7, height: 7)
                } else if device.online {
                    Circle().stroke(p.online, lineWidth: 1.5).frame(width: 7, height: 7)
                } else {
                    Circle().fill(p.subtle.opacity(0.45)).frame(width: 6, height: 6)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 6.5)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                RoundedRectangle(cornerRadius: 7, style: .continuous)
                    .fill(selected ? p.surfaceActive : Color.clear)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 7, style: .continuous)
                    .stroke(selected ? p.border : Color.clear, lineWidth: 1)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.hoverGhost(shape: .roundedRect(7)))
    }

    private func deviceSubtitle(_ device: DeviceRecord) -> String? {
        var parts: [String] = []
        if let group = device.groupName, !group.isEmpty { parts.append(group) }
        if device.isShared {
            parts.append(device.viewOnly ? s.viewOnly : s.sharedBadge)
        }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }

    private func sidebarNavRow(
        icon: String,
        title: String,
        selected: Bool,
        trailingDot: Color? = nil,
        p: AppPalette,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            HStack(spacing: 8) {
                Image(systemName: icon)
                    .font(.system(size: 12.5))
                    .foregroundStyle(selected ? p.ink : p.muted)
                    .frame(width: 16)
                Text(title)
                    .font(.system(size: 12.5, weight: selected ? .semibold : .medium))
                    .foregroundStyle(selected ? p.ink : p.muted)
                    .lineLimit(1)
                Spacer()
                if let trailingDot {
                    Circle().fill(trailingDot).frame(width: 6.5, height: 6.5)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 6.5)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                RoundedRectangle(cornerRadius: 7, style: .continuous)
                    .fill(selected ? p.surfaceActive : Color.clear)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.hoverGhost(shape: .roundedRect(7)))
    }
}
