import AVFoundation
import SwiftUI

struct HomeServerView: View {
    @State private var pair: HomePair?
    @State private var catalog: HomeCatalog?
    @State private var snapshot: HomeDevices?
    @State private var scanned = ""
    @State private var scanning = false
    @State private var busy = false
    @State private var error: String?
    @State private var deviceError: String?
    @State private var updated: Date?
    @State private var pending: Pending?
    @State private var forget = false
    @State private var section = 0
    @State private var filter = ""
    @Environment(\.scenePhase) private var phase

    private struct Pending: Identifiable {
        let device: HomeDevice
        let action: String
        var id: String { device.id + "." + action }
    }

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 14) {
                if let pair {
                    header(pair)
                    if let catalog {
                        Picker("Section", selection: $section) {
                            Text("Devices").tag(0)
                            Text("Tools (\(catalog.tools.count))").tag(1)
                        }
                        .pickerStyle(.segmented)
                        .onChange(of: section) { filter = "" }
                        if error == nil {
                            if section == 0 { devices } else { tools(pair, catalog) }
                        }
                    }
                    if let error {
                        HubErrorCard(text: error) { await refresh() }
                    }
                    Button("Disconnect this iPhone", role: .destructive) { forget = true }
                        .font(.brandCaption).disabled(busy).padding(.vertical, 10)
                } else {
                    pairing
                    if let error { Text(error).foregroundStyle(Brand.danger).font(.brandCaption) }
                }
            }
            .padding()
        }
        .background { AppBackdrop() }
        .navigationTitle("Home Server")
        .navigationBarTitleDisplayMode(.inline)
        .refreshable { await refresh() }
        .task {
            do {
                pair = try HomePair.load()
                if pair != nil { await refresh() }
            } catch { self.error = HomeError.message(error) }
        }
        .onChange(of: phase) {
            if phase == .active, pair != nil { Task { await refresh() } }
            if phase == .background { scanning = false; scanned = ""; pending = nil }
        }
        .alert("Disconnect Home Server?", isPresented: $forget) {
            Button("Disconnect", role: .destructive) {
                do {
                    try HomePair.forget()
                    pair = nil; catalog = nil; snapshot = nil; updated = nil
                    error = nil; deviceError = nil; section = 0; filter = ""
                } catch { self.error = HomeError.message(error) }
            }
            Button("Cancel", role: .cancel) {}
        } message: { Text("This removes the saved code from this iPhone. Revoke it on the server to disable all copies.") }
        .confirmationDialog("Send this action?", isPresented: Binding(get: { pending != nil }, set: { if !$0 { pending = nil } }),
                            titleVisibility: .visible, presenting: pending) { item in
            Button("\(item.action.capitalized) · \(item.device.name)") {
                Task { await command(item) }
            }
            Button("Cancel", role: .cancel) {}
        } message: { item in Text(verbatim: item.device.id) }
    }

    private var pairing: some View {
        RaisedCard {
            Label("Connect over Tailscale", systemImage: "house.fill").font(.brandHeadline)
            Text("Connect to your home network in Tailscale. Scan the Home Server code on your Mac to control devices and run tools directly, without AI.")
                .font(.brandBody).foregroundStyle(ChatSurface.muted)
            if scanning {
                QRScannerView(onCode: { code in
                    scanning = false
                    Task { await refresh(code: code) }
                }, onUnavailable: { scanning = false; error = "Camera unavailable. Paste your code instead." })
                .frame(height: 250).clipShape(RoundedRectangle(cornerRadius: 16))
                Button("Cancel scan") { scanning = false }
            } else {
                SparkCTA(title: "Scan pairing code", systemImage: "qrcode.viewfinder", enabled: !busy) {
                    Task {
                        if await AVCaptureDevice.requestAccess(for: .video) { scanning = true }
                        else { error = "Allow camera access in Settings or paste your code." }
                    }
                }
                DisclosureGroup("Enter code manually") {
                    SecureField("Home Server code", text: $scanned)
                        .autocorrectionDisabled().textInputAutocapitalization(.never)
                        .textFieldStyle(.roundedBorder).padding(.vertical, 8)
                    Button("Connect") {
                        let code = scanned
                        scanned = ""
                        Task { await refresh(code: code) }
                    }.disabled(busy || scanned.isEmpty)
                }.font(.brandCaption)
            }
            if busy { ProgressView("Verifying server…") }
        }
    }

    private func header(_ pair: HomePair) -> some View {
        RaisedCard {
            HStack(spacing: 12) {
                Image(systemName: "house.fill").font(.title2).foregroundStyle(Brand.ribbon)
                VStack(alignment: .leading, spacing: 3) {
                    Text("Private connection").font(.brandHeadline)
                    Text("Tailscale · \(pair.host)").font(.brandCaption).foregroundStyle(ChatSurface.muted)
                }
                Spacer()
                if busy { ProgressView() }
                else {
                    Button { Task { await refresh() } } label: {
                        Image(systemName: "arrow.clockwise").frame(width: 44, height: 44)
                    }.accessibilityLabel("Refresh home server")
                }
            }
            if let updated, error == nil, deviceError == nil {
                Text("Devices checked \(updated, style: .time)").font(.brandCaption).foregroundStyle(ChatSurface.muted)
            }
        }
    }

    private func search(_ prompt: String) -> some View {
        HStack {
            Image(systemName: "magnifyingglass").foregroundStyle(ChatSurface.muted)
            TextField(prompt, text: $filter).autocorrectionDisabled()
            if !filter.isEmpty {
                Button { filter = "" } label: { Image(systemName: "xmark.circle.fill") }.accessibilityLabel("Clear search")
            }
        }.padding(12).background(ChatSurface.control, in: RoundedRectangle(cornerRadius: 14))
    }

    @ViewBuilder private var devices: some View {
        if let deviceError {
            HubErrorCard(text: deviceError) { await refresh() }
        } else if let snapshot {
            if snapshot.devices.isEmpty {
                ContentUnavailableView("No devices yet", systemImage: "lightbulb", description: Text(
                    snapshot.setup == true ? "Add devices to Home Assistant, then select which ones to share in the Mac setup command." :
                    "Check your shared entities in Home Assistant, then pull down to refresh."))
            } else {
                search("Find a device")
                let matches = snapshot.devices.filter { filter.isEmpty || ($0.name + " " + $0.id).localizedCaseInsensitiveContains(filter) }
                if matches.isEmpty { ContentUnavailableView.search(text: filter) }
                ForEach(matches) { device in
                    RaisedCard {
                        HStack {
                            Image(systemName: icon(device.kind)).font(.title3)
                                .foregroundStyle(device.state == "on" ? Brand.cyanInk : ChatSurface.muted)
                            VStack(alignment: .leading) {
                                Text(verbatim: device.name).font(.brandHeadline)
                                Text(verbatim: device.id).font(.caption2).foregroundStyle(ChatSurface.muted)
                            }
                            Spacer()
                            Text(verbatim: device.state).font(.brandCaption).foregroundStyle(ChatSurface.muted)
                        }
                        if !device.actions.isEmpty {
                            HStack {
                                ForEach(device.actions, id: \.self) { action in
                                    Button(action.capitalized) { pending = Pending(device: device, action: action) }
                                        .buttonStyle(.bordered).controlSize(.large)
                                        .disabled(busy || action == device.state)
                                        .accessibilityLabel("\(action.capitalized) \(device.name)")
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    private func icon(_ kind: String) -> String {
        switch kind {
        case "light": "lightbulb.fill"
        case "switch", "input_boolean": "power"
        case "fan": "fan.fill"
        case "media_player": "play.tv.fill"
        case "scene", "script": "play.circle.fill"
        case "climate", "weather": "thermometer.medium"
        default: "sensor.fill"
        }
    }

    @ViewBuilder private func tools(_ pair: HomePair, _ catalog: HomeCatalog) -> some View {
        search("Find a tool")
        let names = catalog.tools.keys.sorted().filter { filter.isEmpty || $0.localizedCaseInsensitiveContains(filter.replacingOccurrences(of: " ", with: "_")) }
        if names.isEmpty { ContentUnavailableView.search(text: filter) }
        ForEach(names, id: \.self) { name in
            if let tool = catalog.tools[name] {
                NavigationLink {
                    HomeToolView(pair: pair, name: name, tool: tool)
                } label: {
                    RaisedCard {
                        HStack {
                            Image(systemName: tool.idempotency_required ? "pencil.circle" : "magnifyingglass.circle")
                                .foregroundStyle(Brand.cyanInk).font(.title2)
                            VStack(alignment: .leading) {
                                Text(verbatim: toolTitle(name)).font(.brandHeadline).foregroundStyle(ChatSurface.text)
                                Text(tool.idempotency_required ? "Confirmation required" : "Read only")
                                    .font(.brandCaption).foregroundStyle(ChatSurface.muted)
                            }
                            Spacer()
                            Image(systemName: "chevron.right").font(.caption).foregroundStyle(ChatSurface.dim)
                        }
                    }
                }.buttonStyle(.plain).disabled(busy)
            }
        }
    }

    @MainActor private func refresh(code: String? = nil) async {
        guard !busy else { return }
        busy = true; error = nil
        defer { busy = false }
        do {
            guard let target = try code.map({ try HomePair(code: $0) }) ?? pair else { return }
            let list = try await target.catalog()
            if code != nil { try target.save() }
            pair = target; catalog = list
            do {
                snapshot = try await target.devices()
                deviceError = nil; updated = Date()
            } catch {
                snapshot = nil
                deviceError = "Home Assistant is unavailable. You can still use Tools."
            }
        } catch {
            self.error = HomeError.message(error)
            catalog = nil; snapshot = nil
        }
    }

    @MainActor private func command(_ item: Pending) async {
        guard let pair, !busy else { return }
        busy = true
        defer { busy = false }
        do {
            snapshot = try await pair.devices(HomeCommand(entity: item.device.id, action: item.action))
            // Some integrations acknowledge before the physical state changes.
            try await Task.sleep(for: .milliseconds(800))
            snapshot = try await pair.devices()
            updated = Date(); deviceError = nil
        } catch {
            deviceError = "The device state is unconfirmed. Refresh before sending another command."
        }
    }
}

private func toolTitle(_ name: String) -> String {
    String(name.split(separator: ".").last ?? "").replacingOccurrences(of: "_", with: " ").capitalized
}

private struct HomeToolView: View {
    let pair: HomePair
    let name: String
    let tool: HomeTool
    @State private var values: [String: String] = [:]
    @State private var running = false
    @State private var confirming = false
    @State private var retry: HomeCall?
    @State private var output: HomeResult?
    @State private var error: String?

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                RaisedCard {
                    let rows = tool.input.fields()
                    let main = rows.filter { $0.needed || ["query","title","kind","year","limit"].contains($0.id) }
                    let extra = rows.filter { item in !main.contains { $0.id == item.id } }
                    Text("Runs directly on the server without a chat or AI request.").font(.brandCaption).foregroundStyle(ChatSurface.muted)
                    ForEach(main) { field($0) }
                    if !extra.isEmpty {
                        DisclosureGroup("More options") { ForEach(extra) { field($0) } }
                    }
                    SparkCTA(title: running ? "Running…" : "Run \(toolTitle(name))", systemImage: "play.fill", enabled: !running) {
                        if tool.idempotency_required { confirming = true }
                        else { Task { await run() } }
                    }
                    if running { ProgressView() }
                    if let error { Text(error).font(.brandCaption).foregroundStyle(Brand.danger) }
                    if retry != nil {
                        Text("If the reply was lost, retrying unchanged inputs uses the same request ID.").font(.brandCaption)
                    }
                }.disabled(running)
                if let output {
                    RaisedCard {
                        Label("Server response", systemImage: "checkmark.circle.fill").font(.brandHeadline)
                        if output.empty { Text("No matching items").foregroundStyle(ChatSurface.muted) }
                        ForEach(output.fields) { item in
                            Divider()
                            Text(verbatim: item.title).font(.brandHeadline)
                            if !item.detail.isEmpty {
                                Text(verbatim: item.detail).font(.brandCaption)
                                    .foregroundStyle(ChatSurface.muted).textSelection(.enabled)
                            }
                        }
                        DisclosureGroup("Full response and IDs") {
                            Text(verbatim: output.raw).font(.system(.footnote, design: .monospaced))
                                .textSelection(.enabled).padding(.top, 8)
                        }
                    }
                }
            }.padding()
        }
        .background { AppBackdrop() }
        .navigationTitle(toolTitle(name)).navigationBarTitleDisplayMode(.inline)
        .confirmationDialog("Run \(toolTitle(name)) on your home server?", isPresented: $confirming, titleVisibility: .visible) {
            Button("Confirm and run") { Task { await run() } }
            Button("Cancel", role: .cancel) {}
        } message: { Text("This action changes server data. Check the selected details first.") }
    }

    @ViewBuilder private func field(_ row: HomeField.Row) -> some View {
        let binding = Binding(get: { values[row.id] ?? "" }, set: { values[row.id] = $0 })
        let label = row.title + (row.needed ? " *" : "")
        if let choices = row.field.choices {
            Picker(label, selection: binding) {
                Text(row.needed ? "Select" : "Default").tag("")
                ForEach(choices, id: \.self) { Text(verbatim: $0).tag($0) }
            }.pickerStyle(.menu).padding(.vertical, 3)
        } else {
            VStack(alignment: .leading, spacing: 5) {
                Text(verbatim: label).font(.brandCaption).foregroundStyle(ChatSurface.muted)
                TextField(row.needed ? "Required" : "Optional", text: binding)
                    .textFieldStyle(.roundedBorder).autocorrectionDisabled().textInputAutocapitalization(.never)
                    .keyboardType(row.field.type == "integer" ? .numbersAndPunctuation : .default)
                    .accessibilityLabel(label)
            }
        }
    }

    @MainActor private func run() async {
        guard !running else { return }
        running = true; error = nil; output = nil
        defer { running = false }
        do {
            let proposed = try HomeCall(name: name, tool: tool, values: values)
            let call = retry.flatMap { $0.body == proposed.body ? $0 : nil } ?? proposed
            if call.key != nil { retry = call }
            output = try await pair.run(call)
            retry = nil
        } catch { self.error = HomeError.message(error) }
    }
}
