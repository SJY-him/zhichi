import SwiftUI

/// Floating minimalist monochrome frosted-glass virtual mouse trackpad following system Light / Dark mode.
struct VirtualMouseOverlay: View {
    @Environment(\.colorScheme) private var colorScheme
    let session: ZhichiSession
    let mouseSpeed: Double
    let scrollSpeed: Double
    let onClose: () -> Void

    @State private var positionOffset: CGSize = .zero
    @State private var dragStartOffset: CGSize = .zero
    @State private var trackLastPt: CGPoint?
    @State private var trackStartPt: CGPoint?
    @State private var scrollLastY: CGFloat?
    @State private var leftHeld = false
    @State private var middleHeld = false
    @State private var rightHeld = false

    private var palette: ZhichiPalette { ZhichiPalette(colorScheme) }

    var body: some View {
        VStack(spacing: 0) {
            // Draggable header bar
            HStack {
                Image(systemName: "computermouse")
                    .font(.system(size: 12, weight: .medium))
                    .foregroundColor(palette.secondaryText)
                Text("虚拟鼠标")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundColor(palette.primaryText)
                Spacer()
                Button(action: onClose) {
                    Image(systemName: "xmark")
                        .font(.system(size: 10.5, weight: .semibold))
                        .foregroundColor(palette.secondaryText)
                        .frame(width: 24, height: 24)
                }
            }
            .padding(.horizontal, 10)
            .frame(height: 32)
            .background(palette.controlFill.opacity(0.6))
            .gesture(
                DragGesture()
                    .onChanged { val in
                        positionOffset = CGSize(
                            width: dragStartOffset.width + val.translation.width,
                            height: dragStartOffset.height + val.translation.height
                        )
                    }
                    .onEnded { _ in
                        dragStartOffset = positionOffset
                    }
            )

            Rectangle().fill(palette.divider).frame(height: 0.6)

            // Trackpad + vertical scroll strip
            HStack(spacing: 0) {
                Rectangle()
                    .fill(Color.clear)
                    .contentShape(Rectangle())
                    .gesture(
                        DragGesture(minimumDistance: 0)
                            .onChanged { val in
                                if trackStartPt == nil {
                                    trackStartPt = val.startLocation
                                    trackLastPt = val.location
                                    return
                                }
                                if let prev = trackLastPt {
                                    let dx = Int16(max(-32000, min(32000, Int((val.location.x - prev.x) * mouseSpeed))))
                                    let dy = Int16(max(-32000, min(32000, Int((val.location.y - prev.y) * mouseSpeed))))
                                    if dx != 0 || dy != 0 {
                                        session.send(.mouseMoveRelative(dx: dx, dy: dy))
                                    }
                                }
                                trackLastPt = val.location
                            }
                            .onEnded { val in
                                if let start = trackStartPt,
                                   hypot(val.location.x - start.x, val.location.y - start.y) < 6 {
                                    session.send(.mouseButton(button: .left, down: true))
                                    session.send(.mouseButton(button: .left, down: false))
                                }
                                trackStartPt = nil
                                trackLastPt = nil
                            }
                    )

                Rectangle()
                    .fill(palette.divider)
                    .frame(width: 0.6)

                ZStack {
                    palette.controlFill.opacity(0.45)
                    VStack(spacing: 4) {
                        Image(systemName: "chevron.up")
                        Image(systemName: "chevron.down")
                    }
                    .font(.system(size: 9, weight: .semibold))
                    .foregroundColor(palette.tertiaryText)
                }
                .frame(width: 28)
                .contentShape(Rectangle())
                .gesture(
                    DragGesture(minimumDistance: 0)
                        .onChanged { val in
                            if let prev = scrollLastY {
                                let dy = Int16(max(-32000, min(32000, Int((prev - val.location.y) * scrollSpeed * 3.0))))
                                if dy != 0 {
                                    session.send(.mouseWheel(dx: 0, dy: dy))
                                }
                            }
                            scrollLastY = val.location.y
                        }
                        .onEnded { _ in
                            scrollLastY = nil
                        }
                )
            }
            .frame(height: 114)

            Rectangle().fill(palette.divider).frame(height: 0.6)

            // Left / Middle / Right physical-style mouse buttons (supports hold-drag)
            HStack(spacing: 0) {
                mouseButtonTile("左键", held: $leftHeld, button: .left)
                Rectangle().fill(palette.divider).frame(width: 0.6)
                mouseButtonTile("中键", held: $middleHeld, button: .middle)
                    .frame(width: 52)
                Rectangle().fill(palette.divider).frame(width: 0.6)
                mouseButtonTile("右键", held: $rightHeld, button: .right)
            }
            .frame(height: 36)
        }
        .frame(width: 224)
        .background(.ultraThinMaterial)
        .background(palette.overlayTint)
        .clipShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .stroke(palette.strongBorder, lineWidth: 0.7)
        )
        .shadow(color: palette.shadowColor, radius: 18, y: 6)
        .offset(positionOffset)
    }

    private func mouseButtonTile(
        _ title: String,
        held: Binding<Bool>,
        button: ZhichiProto.MouseButton
    ) -> some View {
        ZStack {
            (held.wrappedValue ? palette.accentFill : Color.clear)
            Text(title)
                .font(.system(size: 12, weight: .medium))
                .foregroundColor(held.wrappedValue ? palette.accentForeground : palette.primaryText)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .contentShape(Rectangle())
        .gesture(
            DragGesture(minimumDistance: 0)
                .onChanged { _ in
                    if !held.wrappedValue {
                        held.wrappedValue = true
                        session.send(.mouseButton(button: button, down: true))
                    }
                }
                .onEnded { _ in
                    if held.wrappedValue {
                        held.wrappedValue = false
                        session.send(.mouseButton(button: button, down: false))
                    }
                }
        )
    }
}
