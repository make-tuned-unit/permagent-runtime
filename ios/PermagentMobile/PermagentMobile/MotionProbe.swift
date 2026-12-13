// DEBUG-only probe for the Reduce Motion question in the motion review (Q1):
// does a transition's own attached animation play when the state change has no
// animation in its transaction? Launch with `--motion-probe`. Each panel
// toggles a red square with a plain `show.toggle()` (no withAnimation) and a
// 2 s linear fade attached to the transition; a gradual fade means it plays.
#if DEBUG
import SwiftUI

private struct ProbeFade: ViewModifier {
    let opacity: Double
    func body(content: Content) -> some View { content.opacity(opacity) }
}

private extension AnyTransition {
    /// Same construction as the kit's transitions: `.modifier(...).animation(...)`.
    static var probeKit: AnyTransition {
        .modifier(active: ProbeFade(opacity: 0), identity: ProbeFade(opacity: 1)).animation(.linear(duration: 2))
    }
    static var probeOpacity: AnyTransition { .opacity.animation(.linear(duration: 2)) }
}

struct MotionProbeView: View {
    @State private var show = false

    private func square(_ t: AnyTransition) -> some View {
        Color.red.frame(width: 90, height: 90).transition(t)
    }

    var body: some View {
        VStack(spacing: 12) {
            Text("reduceMotion=\(UIAccessibility.isReduceMotionEnabled ? "ON" : "off")").font(.caption)
            HStack(alignment: .top, spacing: 12) {
                VStack { if show { square(.probeKit) } }.frame(width: 90, height: 100)          // A
                ZStack { if show { square(.probeKit) } }.frame(width: 90, height: 100)          // B
                ZStack { if show { square(.probeOpacity) } }.frame(width: 90, height: 100)      // C
                ZStack { if show { square(.probeKit) } }.animation(nil, value: show)           // D
                    .frame(width: 90, height: 100)
            }
            Text("A VStack  B ZStack  C .opacity  D ZStack+animation(nil)").font(.system(size: 9))
        }
        .padding()
        .task {
            // Plain state changes (no withAnimation), repeating so a screenshot
            // loop can catch an insertion and a removal: show 6 s, hide 6 s.
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(6)); show = true
                try? await Task.sleep(for: .seconds(6)); show = false
            }
        }
    }
}
#endif
