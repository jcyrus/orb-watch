import SwiftUI

struct AISettings: View {
    @EnvironmentObject var companion: Companion
    @State private var editing: Credential?
    @State private var saved = Set<Credential>()
    @State private var copy = false
    @State private var remove = false
    @State private var testing = false
    @State private var results = ""

    var body: some View {
        Form {
            Section {
                ForEach(Credential.allCases) { slot in
                    Button {
                        editing = slot
                    } label: {
                        LabeledContent(
                            slot.title,
                            value: saved.contains(slot)
                                ? "Saved"
                                : slot != .shared && saved.contains(.shared) ? "Shared key" : "Add key")
                    }
                }
                Button(testing ? "Testing…" : "Test connection") {
                    testing = true
                    Task {
                        var lines = [String]()
                        for slot in Credential.allCases where saved.contains(slot) {
                            if let key = slot.value {
                                let status = await Self.check(key)
                                lines.append(slot.title + " · " + status)
                            }
                        }
                        results = lines.joined(separator: "\n")
                        testing = false
                    }
                }.disabled(testing || saved.isEmpty)
                if !results.isEmpty { Text(results).font(.footnote) }
            } header: {
                Text("Gemini")
            } footer: {
                Text(
                    "Keys stay in iPhone Keychain. Translate covers text and voice. Overrides take priority over the shared key. If no key is set, the relay uses the watch configuration. Testing checks model access without sending audio."
                )
            }
            Section {
                if !companion.trusted { Text(companion.linkHint).font(.footnote) }
                if let copied = companion.copied {
                    LabeledContent("Copied keys", value: copied ? "On watch" : "None")
                }
                Button("Copy keys to watch") { copy = true }
                    .disabled(!companion.trusted || saved.isEmpty || companion.busy)
                    .confirmationDialog(
                        "Replace the copied Gemini keys?", isPresented: $copy, titleVisibility: .visible
                    ) {
                        Button("Copy keys") { companion.request("copy") }
                    } message: {
                        Text(
                            "This sends the active keys over the paired connection for standalone Wi-Fi use. The watch stores them in a private file without Keychain encryption."
                        )
                    }
                Button("Remove copied keys", role: .destructive) { remove = true }
                    .disabled(!companion.trusted || companion.busy)
                    .confirmationDialog(
                        "Remove copies from this watch?", isPresented: $remove, titleVisibility: .visible
                    ) {
                        Button("Remove copies", role: .destructive) { companion.request("remove") }
                    }
                if companion.busy { ProgressView() }
                if !companion.message.isEmpty && companion.message != "Cards synced." {
                    Text(companion.message).font(.footnote)
                }
            } header: {
                Text("Standalone Wi-Fi")
            } footer: {
                Text(
                    "Removing a copy restores the watch’s original configuration. Changes on this iPhone don’t automatically change watch keys."
                )
            }
            NavigationLink {
                OfflineLanguages()
            } label: {
                LabeledContent("Offline Languages", value: "Future")
            }
        }.navigationTitle("AI Services")
            .onAppear { refresh() }
            .sheet(item: $editing, onDismiss: refresh) { slot in KeyEditor(slot: slot) }
    }

    func refresh() {
        saved = Set(Credential.allCases.filter { $0.value != nil })
        results = ""
    }
    static func check(_ key: String) async -> String {
        var request = URLRequest(
            url: URL(string: "https://generativelanguage.googleapis.com/v1beta/models?pageSize=1")!)
        request.setValue(key, forHTTPHeaderField: "x-goog-api-key")
        request.timeoutInterval = 12
        let session = URLSession(configuration: .ephemeral)
        defer { session.invalidateAndCancel() }
        do {
            let (_, response) = try await session.data(for: request)
            switch (response as? HTTPURLResponse)?.statusCode {
            case 200: return "Connected"
            case 400, 401, 403: return "Check key and permissions"
            case 429: return "Quota exceeded"
            default: return "Service unavailable"
            }
        } catch { return "Check internet connection" }
    }
}

private struct KeyEditor: View {
    let slot: Credential
    @Environment(\.dismiss) var dismiss
    @State private var text = ""
    @State private var reveal = false
    @State private var error = false
    @State private var removing = false
    @State private var existing = false

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Group {
                        if reveal {
                            TextField("Gemini API key", text: $text)
                        } else {
                            SecureField("Gemini API key", text: $text)
                        }
                    }.textInputAutocapitalization(.never).autocorrectionDisabled().privacySensitive()
                    Toggle("Show key", isOn: $reveal)
                    if error {
                        Text("Keychain update failed. Unlock your phone and try again.").foregroundStyle(.red)
                    }
                } footer: {
                    Text("Saving replaces this iPhone key only.")
                }
                if existing {
                    Button("Remove key", role: .destructive) { removing = true }
                        .confirmationDialog(
                            "Remove this iPhone key?", isPresented: $removing, titleVisibility: .visible
                        ) {
                            Button("Remove", role: .destructive) { store(nil) }
                        }
                }
            }.navigationTitle(slot.title).navigationBarTitleDisplayMode(.inline)
                .onAppear {
                    if let saved = slot.value {
                        text = saved
                        existing = true
                    }
                }
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                    ToolbarItem(placement: .confirmationAction) {
                        Button("Save") { store(text) }.disabled(
                            text.isEmpty || text.utf8.count > 256
                                || !text.utf8.allSatisfy { (33...126).contains($0) })
                    }
                }
        }
    }
    func store(_ value: String?) { if slot.store(value) { dismiss() } else { error = true } }
}

struct OfflineLanguages: View {
    var body: some View {
        List {
            Section("Future feature") {
                Label("Offline translation is planned", systemImage: "globe")
                Text(
                    "With a nearby iPhone, your watch could translate speech without an internet connection. Downloads and local voices aren’t available yet."
                )
            }
            Section("Planned languages") {
                LabeledContent("English ↔ Vietnamese", value: "First")
                LabeledContent("English ↔ Chinese", value: "Later")
            }
        }.navigationTitle("Offline Languages")
    }
}
