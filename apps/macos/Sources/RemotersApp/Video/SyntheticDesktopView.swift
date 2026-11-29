import SwiftUI

/// Deterministic synthetic remote desktop wallpaper & workspace rendered ONLY in `--ui-fixture`
/// mode so visual verification screenshots contain zero real personal data.
public struct SyntheticDesktopView: View {
    public let hostTitle: String
    public let hostAddress: String
    public let isDark: Bool
    public let compactPreview: Bool

    public init(hostTitle: String, hostAddress: String, isDark: Bool, compactPreview: Bool = false) {
        self.hostTitle = hostTitle
        self.hostAddress = hostAddress
        self.isDark = isDark
        self.compactPreview = compactPreview
    }

    public var body: some View {
        ZStack {
            // Subtle architectural studio wallpaper gradient
            LinearGradient(
                colors: isDark
                    ? [Color(hex: 0x0B1020), Color(hex: 0x101A2F), Color(hex: 0x0C1322)]
                    : [Color(hex: 0x1D2B45), Color(hex: 0x263B5E), Color(hex: 0x1A263C)],
                startPoint: .topLeading,
                endPoint: .bottomTrailing
            )

            // Soft radial studio light
            RadialGradient(
                colors: [Color(hex: 0x3B82F6, alpha: 0.22), Color.clear],
                center: .topLeading,
                startRadius: 20,
                endRadius: 520
            )

            VStack(spacing: 0) {
                // Synthetic remote top menu bar
                HStack(spacing: 12) {
                    Image(systemName: "apple.logo")
                        .font(.system(size: 11, weight: .semibold))
                    Text("Studio Code").font(.system(size: 11, weight: .semibold))
                    Text("File").font(.system(size: 11)).opacity(0.8)
                    Text("Edit").font(.system(size: 11)).opacity(0.8)
                    Text("View").font(.system(size: 11)).opacity(0.8)
                    Text("Window").font(.system(size: 11)).opacity(0.8)
                    Spacer()
                    Text("\(hostTitle) · \(hostAddress)")
                        .font(.system(size: 10.5, design: .monospaced))
                        .opacity(0.75)
                    Text("14:25")
                        .font(.system(size: 11, weight: .medium, design: .monospaced))
                }
                .foregroundStyle(Color.white.opacity(0.9))
                .padding(.horizontal, 14)
                .frame(height: 24)
                .background(Color.black.opacity(0.32))

                Spacer()

                // Synthetic remote IDE window centered on desktop
                HStack(spacing: 18) {
                    VStack(spacing: 0) {
                        HStack(spacing: 7) {
                            Circle().fill(Color(hex: 0xFF5F56)).frame(width: 9, height: 9)
                            Circle().fill(Color(hex: 0xFFBD2E)).frame(width: 9, height: 9)
                            Circle().fill(Color(hex: 0x27C93F)).frame(width: 9, height: 9)
                            Spacer()
                            Text("video_pipeline.rs — remoters")
                                .font(.system(size: 11, weight: .medium, design: .monospaced))
                                .foregroundStyle(Color.white.opacity(0.75))
                            Spacer()
                        }
                        .padding(.horizontal, 12)
                        .frame(height: 28)
                        .background(Color(hex: 0x161B26))

                        HStack(spacing: 0) {
                            VStack(alignment: .leading, spacing: 7) {
                                Text("crates/desktop-engine")
                                    .font(.system(size: 10, weight: .semibold))
                                    .foregroundStyle(Color.white.opacity(0.45))
                                ForEach(["lib.rs", "video_pipeline.rs", "coherence.rs", "replay_dvr.rs", "soft_kvm.rs"], id: \.self) { file in
                                    HStack(spacing: 6) {
                                        Image(systemName: "doc.text")
                                            .font(.system(size: 10))
                                            .foregroundStyle(file == "video_pipeline.rs" ? Color(hex: 0x60A5FA) : Color.white.opacity(0.45))
                                        Text(file)
                                            .font(.system(size: 11, design: .monospaced))
                                            .foregroundStyle(file == "video_pipeline.rs" ? Color.white : Color.white.opacity(0.65))
                                    }
                                }
                                Spacer()
                            }
                            .padding(compactPreview ? 8 : 12)
                            .frame(width: compactPreview ? 132 : 175, alignment: .leading)
                            .background(Color(hex: 0x111622))

                            VStack(alignment: .leading, spacing: compactPreview ? 4 : 6) {
                                codeLine("01", "pub fn enqueue_zero_copy(buffer: &CVPixelBuffer) {", accent: true)
                                codeLine("02", "    // 8-bit SDR -> sRGB 1-13-1; 10-bit -> PQ BT.2020", accent: false, muted: true)
                                codeLine("03", "    layer.enqueue_on_video_queue(buffer);", accent: false)
                                codeLine("04", "    coherence_windows.broadcast_crop(buffer);", accent: false)
                                codeLine("05", "}", accent: true)
                                Divider().overlay(Color.white.opacity(0.08)).padding(.vertical, compactPreview ? 3 : 6)
                                HStack(spacing: 10) {
                                    Label("119.6 fps · HEVC 10-bit", systemImage: "waveform.path.ecg")
                                        .font(.system(size: compactPreview ? 9.5 : 10.5, design: .monospaced))
                                        .foregroundStyle(Color(hex: 0x34D399))
                                    Text("Synthetic Fixture Desktop")
                                        .font(.system(size: compactPreview ? 9.5 : 10.5, design: .monospaced))
                                        .foregroundStyle(Color.white.opacity(0.45))
                                }
                                Spacer()
                            }
                            .padding(compactPreview ? 10 : 14)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(Color(hex: 0x0D111A))
                        }
                    }
                    .frame(maxWidth: compactPreview ? 540 : 620, maxHeight: compactPreview ? 164 : 320)
                    .clipShape(RoundedRectangle(cornerRadius: 11, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 11, style: .continuous)
                            .stroke(Color.white.opacity(0.14), lineWidth: 1)
                    )
                    .shadow(color: .black.opacity(0.45), radius: compactPreview ? 12 : 24, y: compactPreview ? 6 : 12)
                }
                .padding(.horizontal, compactPreview ? 16 : 24)
                .padding(.trailing, compactPreview ? 0 : 180)

                Spacer()

                if !compactPreview {
                    // Synthetic macOS Dock pill
                    HStack(spacing: 12) {
                        let dockItems: [(String, Color)] = [
                            ("finder", Color(hex: 0x3B82F6)),
                            ("terminal", Color(hex: 0x1F2937)),
                            ("safari", Color(hex: 0x0EA5E9)),
                            ("folder", Color(hex: 0x10B981)),
                        ]
                        ForEach(dockItems, id: \.0) { _, color in
                            RoundedRectangle(cornerRadius: 7, style: .continuous)
                                .fill(color.gradient)
                                .frame(width: 28, height: 28)
                        }
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 6)
                    .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                            .stroke(Color.white.opacity(0.16), lineWidth: 1)
                    )
                    .padding(.bottom, 12)
                }
            }
        }
    }

    private func codeLine(_ num: String, _ text: String, accent: Bool, muted: Bool = false) -> some View {
        HStack(spacing: 10) {
            Text(num)
                .font(.system(size: 10.5, design: .monospaced))
                .foregroundStyle(Color.white.opacity(0.32))
            Text(text)
                .font(.system(size: 11.5, design: .monospaced))
                .foregroundStyle(
                    accent ? Color(hex: 0x60A5FA)
                        : (muted ? Color.white.opacity(0.48) : Color.white.opacity(0.9))
                )
        }
    }
}
