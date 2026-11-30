import SwiftUI

public struct ApprovalModalView: View {
    public let request: PendingApprovalRequest
    public let totalPending: Int
    public let palette: AppPalette
    public let strings: L10nStrings
    public let onRespond: (Bool, Bool) -> Void

    public var body: some View {
        let p = palette
        let s = strings
        let urgent = request.remainingSecs <= 8
        let progress = request.totalSecs > 0
            ? max(0, min(1, Double(request.remainingSecs) / Double(request.totalSecs)))
            : 0

        ZStack {
            Color.black.opacity(p.isDark ? 0.68 : 0.44)
                .ignoresSafeArea()

            VStack(alignment: .leading, spacing: 16) {
                // Header
                HStack(alignment: .top, spacing: 12) {
                    ZStack {
                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                            .fill(p.amberBg)
                            .overlay(RoundedRectangle(cornerRadius: 10).stroke(p.amberBorder, lineWidth: 1))
                        Image(systemName: "bell.badge.fill")
                            .font(.system(size: 16))
                            .foregroundStyle(p.amber)
                    }
                    .frame(width: 38, height: 38)

                    VStack(alignment: .leading, spacing: 3) {
                        HStack(spacing: 8) {
                            Text(s.approvalTitle)
                                .font(.system(size: 16, weight: .semibold))
                                .foregroundStyle(p.ink)
                            if totalPending > 1 {
                                tagBadge("+\(totalPending - 1)", p: p)
                            }
                        }
                        Text(s.approvalSubtitle)
                            .font(.system(size: 12.5))
                            .foregroundStyle(p.muted)
                    }

                    Spacer()

                    Text(s.fmtApprovalCountdown(request.remainingSecs))
                        .font(.system(size: 12, weight: .semibold, design: .monospaced))
                        .foregroundStyle(urgent ? p.danger : p.ink)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 4)
                        .background(
                            Capsule().fill(urgent ? p.dangerBg : p.surface)
                        )
                        .overlay(
                            Capsule().stroke(urgent ? p.dangerBorder : p.border, lineWidth: 1)
                        )
                }

                // Countdown progress bar
                GeometryReader { geo in
                    ZStack(alignment: .leading) {
                        Capsule().fill(p.surface).frame(height: 4)
                        Capsule()
                            .fill(urgent ? p.danger : p.amber)
                            .frame(width: geo.size.width * progress, height: 4)
                    }
                }
                .frame(height: 4)

                // Requester detail card
                VStack(spacing: 10) {
                    detailRow(s.approvalRequesterLabel, request.requester, mono: false, p: p)
                    Divider().overlay(p.border)
                    detailRow(s.approvalSourceIpLabel, request.sourceIp, mono: true, p: p)
                    Divider().overlay(p.border)
                    HStack {
                        Text(s.approvalAccessLabel)
                            .font(.system(size: 12))
                            .foregroundStyle(p.muted)
                        Spacer()
                        Text(request.requestedViewOnly ? s.approvalAccessViewOnly : s.approvalAccessControl)
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(request.requestedViewOnly ? p.muted : p.amber)
                            .padding(.horizontal, 9)
                            .padding(.vertical, 3)
                            .background(
                                Capsule().fill(request.requestedViewOnly ? p.canvas : p.amberBg)
                            )
                            .overlay(
                                Capsule().stroke(request.requestedViewOnly ? p.border : p.amberBorder, lineWidth: 1)
                            )
                    }
                }
                .padding(14)
                .background(p.surface, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10).stroke(p.border, lineWidth: 1))

                Text(s.approvalTimeoutHint)
                    .font(.system(size: 11.5))
                    .foregroundStyle(p.subtle)

                // Actions
                HStack(spacing: 8) {
                    Button {
                        onRespond(false, false)
                    } label: {
                        Label(s.approvalDeny, systemImage: "xmark")
                            .font(.system(size: 13, weight: .medium))
                            .foregroundStyle(p.danger)
                            .padding(.horizontal, 14)
                            .frame(height: 34)
                            .background(p.dangerBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 8).stroke(p.dangerBorder, lineWidth: 1))
                    }
                    .buttonStyle(.hoverDanger(shape: .roundedRect(8)))

                    Spacer()

                    if request.requestedViewOnly {
                        Button {
                            onRespond(true, true)
                        } label: {
                            Label(s.approvalAllowViewOnly, systemImage: "eye")
                                .font(.system(size: 13, weight: .medium))
                                .foregroundStyle(p.ctaText)
                                .padding(.horizontal, 13)
                                .frame(height: 34)
                                .background(
                                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                                        .fill(p.ctaBg)
                                )
                        }
                        .buttonStyle(.hoverPrimary(shape: .roundedRect(8)))
                    } else {
                        Button {
                            onRespond(true, true)
                        } label: {
                            Label(s.approvalAllowViewOnly, systemImage: "eye")
                                .font(.system(size: 13, weight: .medium))
                                .foregroundStyle(p.ink)
                                .padding(.horizontal, 13)
                                .frame(height: 34)
                                .background(
                                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                                        .fill(p.surface)
                                )
                                .overlay(
                                    RoundedRectangle(cornerRadius: 8)
                                        .stroke(p.border, lineWidth: 1)
                                )
                        }
                        .buttonStyle(.hoverSurface(shape: .roundedRect(8)))
                    }

                    if !request.requestedViewOnly {
                        Button {
                            onRespond(true, false)
                        } label: {
                            Label(s.approvalAllowControl, systemImage: "checkmark")
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundStyle(p.ctaText)
                                .padding(.horizontal, 14)
                                .frame(height: 34)
                                .background(p.ctaBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }
                        .buttonStyle(.hoverPrimary(shape: .roundedRect(8)))
                    }
                }
            }
            .padding(22)
            .frame(width: 492)
            .background(p.canvas, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 14).stroke(p.border, lineWidth: 1))
            .shadow(color: .black.opacity(0.36), radius: 28, y: 12)
        }
    }

    private func detailRow(_ label: String, _ value: String, mono: Bool, p: AppPalette) -> some View {
        HStack {
            Text(label)
                .font(.system(size: 12))
                .foregroundStyle(p.muted)
            Spacer()
            Text(value)
                .font(mono ? .system(size: 12.5, weight: .medium, design: .monospaced) : .system(size: 12.5, weight: .semibold))
                .foregroundStyle(p.ink)
        }
    }
}

public struct UpdatePopoverView: View {
    @Bindable public var store: AppStore
    public let palette: AppPalette
    private var s: L10nStrings { store.strings }

    public var body: some View {
        let p = palette
        VStack(alignment: .leading, spacing: 10) {
            switch store.updatePhase {
            case .available(let version, let notes, let assetName, let sizeBytes):
                HStack {
                    Text("\(s.updateAvailable) · v\(version)")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(p.ink)
                    Spacer()
                    Text(Formatters.bytes(sizeBytes))
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(p.subtle)
                }
                Text(notes)
                    .font(.system(size: 12))
                    .foregroundStyle(p.muted)
                    .fixedSize(horizontal: false, vertical: true)
                Text(assetName)
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(p.subtle)
                HStack {
                    Button {
                        store.updatePhase = .downloading(version: version, downloaded: 14_800_000, total: sizeBytes)
                    } label: {
                        Label(s.updateDownloadInstall, systemImage: "arrow.down.circle")
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(p.ctaText)
                            .padding(.horizontal, 12)
                            .frame(height: 28)
                            .background(p.ctaBg, in: RoundedRectangle(cornerRadius: 7))
                    }
                    .buttonStyle(.hoverPrimary(shape: .roundedRect(7)))
                    Spacer()
                }

            case .downloading(let version, let downloaded, let total):
                let frac = total > 0 ? min(1, Double(downloaded) / Double(total)) : 0
                Text("\(s.updateDownloading) v\(version)")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(p.ink)
                ProgressView(value: frac)
                Text("\(Formatters.bytes(downloaded)) / \(Formatters.bytes(total))")
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(p.subtle)

            case .ready(let version, let verified):
                HStack(spacing: 6) {
                    Image(systemName: "checkmark.seal.fill").foregroundStyle(p.online)
                    Text("v\(version) · \(verified ? s.updateSha256Verified : "")")
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(p.ink)
                }
                Button {
                    store.updatePopoverOpen = false
                } label: {
                    Text(s.updateOpenInstaller)
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(p.ctaText)
                        .padding(.horizontal, 12)
                        .frame(height: 28)
                        .background(p.ctaBg, in: RoundedRectangle(cornerRadius: 7))
                }
                .buttonStyle(.hoverPrimary(shape: .roundedRect(7)))

            default:
                Text(s.checkForUpdates)
                    .font(.system(size: 12.5))
                    .foregroundStyle(p.muted)
            }
        }
        .padding(14)
        .frame(width: 340)
        .background(p.canvas, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 11).stroke(p.border, lineWidth: 1))
        .shadow(color: .black.opacity(0.28), radius: 20, y: 8)
    }
}
