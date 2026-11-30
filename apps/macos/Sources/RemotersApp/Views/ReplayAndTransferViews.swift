import AppKit
import SwiftUI

public struct RewindScrubberOverlay: View {
    public let rewind: RewindState
    public let palette: AppPalette
    public let strings: L10nStrings
    public let onStep: (Double) -> Void
    public let onTogglePlay: () -> Void
    public let onSeekFraction: (Double) -> Void
    public let onSaveClip: () -> Void
    public let onReturnLive: () -> Void

    public var body: some View {
        let p = palette
        let s = strings
        let behindText = rewind.behindLiveSecs < 0.05
            ? "\(s.replayBadge) 0.0s"
            : String(format: "%@ -%.1fs", s.replayBadge, rewind.behindLiveSecs)

        VStack(spacing: 10) {
            // Row 1: Amber REPLAY badge | -5s / Play-Pause / +5s | Save clip + Live
            HStack(spacing: 10) {
                HStack(spacing: 6) {
                    Circle().fill(Color(hex: 0xF59E0B)).frame(width: 6, height: 6)
                    Text(behindText)
                        .font(.system(size: 11, weight: .semibold, design: .monospaced).monospacedDigit())
                        .foregroundStyle(p.amber)
                }
                .padding(.horizontal, 9)
                .frame(height: 24)
                .background(p.amberBg, in: Capsule())
                .overlay(Capsule().stroke(p.amberBorder, lineWidth: 1))

                Spacer()

                HStack(spacing: 5) {
                    stepBtn("-5s", p: p) { onStep(-5) }
                    Button(action: onTogglePlay) {
                        Image(systemName: rewind.playing ? "pause.fill" : "play.fill")
                            .font(.system(size: 11.5))
                            .foregroundStyle(p.ink)
                            .frame(width: 28, height: 28)
                            .background(p.hudBadgeBg, in: Circle())
                            .overlay(Circle().stroke(p.hudDivider, lineWidth: 1))
                    }
                    .buttonStyle(.hoverSurface(shape: .circle))
                    .help(rewind.playing ? s.replayPause : s.replayPlay)
                    stepBtn("+5s", p: p) { onStep(5) }
                }

                Spacer()

                HStack(spacing: 6) {
                    Button(action: onSaveClip) {
                        Label(s.replaySaveClip, systemImage: "film")
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(p.ink)
                            .padding(.horizontal, 10)
                            .frame(height: 26)
                            .background(p.hudBadgeBg, in: Capsule())
                            .overlay(Capsule().stroke(p.hudDivider, lineWidth: 1))
                    }
                    .buttonStyle(.hoverSurface(shape: .capsule))

                    Button(action: onReturnLive) {
                        HStack(spacing: 5) {
                            Circle().fill(Color(hex: 0x10B981)).frame(width: 6, height: 6)
                            Text(s.replayLive)
                                .font(.system(size: 11.5, weight: .semibold))
                        }
                        .foregroundStyle(p.ctaText)
                        .padding(.horizontal, 11)
                        .frame(height: 26)
                        .background(p.ctaBg, in: Capsule())
                    }
                    .buttonStyle(.hoverPrimary(shape: .capsule))
                }
            }

            // Row 2: Interactive timeline bar with keyframe ticks
            HStack(spacing: 10) {
                Text("-\(Int(rewind.durationSecs.rounded()))s")
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(p.subtle)

                GeometryReader { geo in
                    let w = max(1, geo.size.width)
                    ZStack(alignment: .leading) {
                        Capsule()
                            .fill(p.hudTrackBg)
                            .frame(height: 5)

                        // Keyframe tick markers
                        ForEach(Array(rewind.keyframeFractions.enumerated()), id: \.offset) { _, frac in
                            Rectangle()
                                .fill(p.ink.opacity(0.35))
                                .frame(width: 1.5, height: 9)
                                .offset(x: max(0, min(w - 2, w * frac)))
                        }

                        // Active elapsed fill
                        Capsule()
                            .fill(Color(hex: 0xF59E0B))
                            .frame(width: max(4, w * rewind.progressFraction), height: 5)

                        // Scrubber thumb
                        Circle()
                            .fill(Color(hex: 0xF59E0B))
                            .frame(width: 12, height: 12)
                            .overlay(Circle().stroke(p.isDark ? Color(hex: 0x141414) : Color.white, lineWidth: 2))
                            .offset(x: max(0, min(w - 12, w * rewind.progressFraction - 6)))
                    }
                    .frame(maxHeight: .infinity)
                    .contentShape(Rectangle())
                    .gesture(
                        DragGesture(minimumDistance: 0)
                            .onChanged { value in
                                let frac = max(0, min(1, value.location.x / w))
                                onSeekFraction(frac)
                            }
                    )
                }
                .frame(height: 18)

                Text(s.replayLive.uppercased())
                    .font(.system(size: 10.5, weight: .medium, design: .monospaced))
                    .foregroundStyle(p.subtle)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .frame(width: 540)
        .background(p.hudBg, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).stroke(p.hudBorder, lineWidth: 1))
        .shadow(color: .black.opacity(0.34), radius: 18, y: 6)
    }

    private func stepBtn(_ label: String, p: AppPalette, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(label)
                .font(.system(size: 11, weight: .medium, design: .monospaced))
                .foregroundStyle(p.ink)
                .padding(.horizontal, 8)
                .frame(height: 24)
                .background(p.hudBadgeBg, in: Capsule())
        }
        .buttonStyle(.hoverSurface(shape: .capsule))
    }
}

public struct SavedReplayToastView: View {
    public let toast: SavedClipToast
    public let palette: AppPalette
    public let strings: L10nStrings
    public let onDismiss: () -> Void

    public var body: some View {
        let p = palette
        HStack(spacing: 10) {
            Image(systemName: "checkmark.circle.fill")
                .font(.system(size: 14))
                .foregroundStyle(p.online)
            VStack(alignment: .leading, spacing: 1) {
                Text(strings.fmtReplaySaved(toast.durationSecs, Formatters.bytes(toast.sizeBytes)))
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(p.ink)
                Text(toast.fileName)
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(p.subtle)
                    .lineLimit(1)
            }
            Button {
                NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: toast.fullPath)])
            } label: {
                Label(strings.replayShowInFolder, systemImage: "folder")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(p.ink)
                    .padding(.horizontal, 8)
                    .frame(height: 24)
                    .background(p.hudBadgeBg, in: Capsule())
            }
            .buttonStyle(.hoverSurface(shape: .capsule))

            Button(action: onDismiss) {
                Image(systemName: "xmark")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(p.subtle)
                    .frame(width: 20, height: 20)
            }
            .buttonStyle(.hoverGhost(shape: .circle))
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(p.hudBg, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 11).stroke(p.hudBorder, lineWidth: 1))
        .shadow(color: .black.opacity(0.28), radius: 14, y: 4)
    }
}

public struct TransferProgressToastView: View {
    public let progress: TransferProgress
    public let palette: AppPalette
    public let strings: L10nStrings
    public let onCancel: () -> Void

    public var body: some View {
        let p = palette
        let frac = max(0.0, min(1.0, Double(progress.percent) / 100.0))

        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 7) {
                Image(systemName: "doc.fill")
                    .font(.system(size: 12))
                    .foregroundStyle(p.muted)
                Text(progress.fileName)
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(p.ink)
                    .lineLimit(1)
                if progress.totalFiles > 1 {
                    Text("\(progress.fileIndex)/\(progress.totalFiles)")
                        .font(.system(size: 10.5, design: .monospaced))
                        .foregroundStyle(p.muted)
                        .padding(.horizontal, 5)
                        .padding(.vertical, 1)
                        .background(p.hudBadgeBg, in: RoundedRectangle(cornerRadius: 4))
                }
                Spacer()
                Button(action: onCancel) {
                    Image(systemName: "xmark")
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(p.muted)
                        .frame(width: 20, height: 20)
                }
                .buttonStyle(.hoverGhost(shape: .circle))
                .help(strings.cancelTransfer)
            }

            GeometryReader { geo in
                ZStack(alignment: .leading) {
                    Capsule().fill(p.hudTrackBg).frame(height: 4)
                    Capsule().fill(p.accent).frame(width: geo.size.width * frac, height: 4)
                }
            }
            .frame(height: 4)

            HStack {
                Text("\(progress.percent)% · \(Formatters.bytes(progress.bytesSent)) / \(Formatters.bytes(progress.totalBytes))")
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(p.muted)
                Spacer()
                Text(Formatters.byteRate(progress.speedBytesPerSec))
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(p.subtle)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
        .frame(width: 336)
        .background(p.hudBg, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12).stroke(p.hudBorder, lineWidth: 1))
        .shadow(color: .black.opacity(0.28), radius: 14, y: 4)
    }
}

public struct LargeClipboardPromptPill: View {
    public let prompt: LargeClipboardPrompt
    public let palette: AppPalette
    public let strings: L10nStrings
    public let onSendAnyway: () -> Void
    public let onDismiss: () -> Void

    public var body: some View {
        let p = palette
        HStack(spacing: 10) {
            Text(strings.fmtClipboardExceedsLimit(prompt.fileCount, Formatters.bytes(prompt.totalBytes)))
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(p.ink)
            Button(action: onSendAnyway) {
                Text(strings.sendAnyway)
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(p.ctaText)
                    .padding(.horizontal, 10)
                    .frame(height: 24)
                    .background(p.ctaBg, in: Capsule())
            }
            .buttonStyle(.hoverPrimary(shape: .capsule))
            Button(action: onDismiss) {
                Image(systemName: "xmark")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(p.muted)
                    .frame(width: 20, height: 20)
            }
            .buttonStyle(.hoverGhost(shape: .circle))
        }
        .padding(.leading, 14)
        .padding(.trailing, 10)
        .padding(.vertical, 6)
        .background(p.hudBg, in: Capsule())
        .overlay(Capsule().stroke(p.hudBorder, lineWidth: 1))
        .shadow(color: .black.opacity(0.28), radius: 14, y: 4)
    }
}
