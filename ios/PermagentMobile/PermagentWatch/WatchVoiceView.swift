// The Chat button's destination. With a direct-voice credential the watch
// talks to the hub itself (WatchVoiceClient); without one, or after direct
// voice gives up, it is the phone-relay chat (WatchChatView) as before.

import SwiftUI

struct WatchChatEntry: View {
    @ObservedObject private var voice = WatchVoiceProvisioning.shared
    @State private var useRelay = false

    var body: some View {
        if let credential = voice.credential, credential.isUsable, !useRelay {
            WatchVoiceView(credential: credential) { useRelay = true }
        } else {
            WatchChatView()
        }
    }
}

struct WatchVoiceView: View {
    let credential: WatchVoiceCredential
    var useRelay: () -> Void

    @EnvironmentObject private var relay: WatchRelay
    @Environment(\.dismiss) private var dismiss
    @StateObject private var client = WatchVoiceClient()

    var body: some View {
        ZStack {
            ChatSurface.bg.ignoresSafeArea()
            ScrollView {
                VStack(spacing: 6) {
                    let size: CGFloat = client.transcript.isEmpty && client.reply.isEmpty ? 64 : 44
                    Button { client.orbTapped() } label: {
                        VoiceOrbView(level: orbLevel, speaking: client.phase == .speaking,
                                     thinking: thinking, listening: client.phase == .listening)
                            .frame(width: size, height: size)
                    }
                    .buttonStyle(.pressableUndimmed)
                    .disabled(orbHint == nil)
                    .accessibilityHidden(orbHint == nil)
                    .accessibilityLabel(orbHint ?? client.phase.label)

                    Text(client.phase.label)
                        .font(.caption)
                        .foregroundStyle(ChatSurface.muted)
                        .accessibilityIdentifier("watchVoiceState")

                    if client.phase == .listening && client.transcript.isEmpty && client.reply.isEmpty && client.toast == nil {
                        Text("Pause or tap the orb to send.")
                            .font(.caption)
                            .foregroundStyle(ChatSurface.muted)
                            .multilineTextAlignment(.center)
                    }
                    if !client.transcript.isEmpty {
                        Text(client.transcript)
                            .font(.caption)
                            .foregroundStyle(ChatSurface.muted)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .accessibilityIdentifier("watchVoiceTranscript")
                            .transition(.enterScaleFade)
                    }
                    if !client.reply.isEmpty {
                        Text(client.reply)
                            .font(.body)
                            .foregroundStyle(ChatSurface.text)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .accessibilityIdentifier("watchVoiceReply")
                            .transition(.enterScaleFade)
                    }
                    if let toast = client.toast {
                        Text(toast)
                            .font(.caption)
                            .foregroundStyle(Brand.warning)
                            .multilineTextAlignment(.center)
                            .accessibilityIdentifier("watchVoiceToast")
                            .transition(.enterScaleFade)
                    }
                    if client.directUnavailable {
                        Group {
                        Button("Retry") { client.retry() }
                            .font(.caption)
                            .tint(ChatSurface.spark)
                        if relay.paired {
                            Button("Use iPhone") {
                                client.finish()
                                useRelay()
                            }
                            .font(.caption)
                            .tint(ChatSurface.ember)
                        }
                        }
                        .transition(.enterScaleFade)
                    }

                    Button {
                        client.finish()
                        dismiss()
                    } label: {
                        Label("Finish", systemImage: "stop.fill")
                            .font(.headline)
                            .foregroundStyle(ChatSurface.text)
                            .frame(maxWidth: .infinity, minHeight: 44)
                            .background(ChatSurface.raised, in: Capsule())
                    }
                    .buttonStyle(.pressable)
                    .accessibilityLabel("Finish conversation")
                }
                .padding(.horizontal, 6)
                .motion(Motion.enter, value: client.transcript.isEmpty)
                .motion(Motion.enter, value: client.reply.isEmpty)
                .motion(Motion.enter, value: client.toast)
                .motion(Motion.enter, value: client.directUnavailable)
            }
        }
        .navigationTitle(relay.agentName)
        .onAppear { client.start(credential: credential) }
        .onDisappear { client.finish() }
    }

    private var thinking: Bool {
        client.phase == .transcribing || client.phase == .thinking || client.phase == .connecting
    }

    private var orbLevel: Double {
        switch client.phase {
        case .listening: return client.level
        case .speaking: return 0.5
        case .transcribing, .thinking: return 0.2
        default: return 0
        }
    }

    private var orbHint: String? {
        switch client.phase {
        case .ready: return "Talk"
        case .listening: return "Send now"
        case .speaking: return "Stop speaking"
        case .paused: return "Resume voice"
        case .failed: return "Reconnect"
        default: return nil
        }
    }
}
