import SwiftUI

struct ShareView: View {
    @EnvironmentObject var companion: Companion
    @EnvironmentObject var bridge: BLECentralBridge
    @State private var editor: Editor?
    @State private var reload = false
    @State private var replace = false

    private struct Editor: Identifiable {
        var id: Int
        var card: ShareCard
    }

    var body: some View {
        List {
            if let card = companion.deck.current {
                OrbFace(
                    card: card, position: "CARD \(companion.deck.selected+1) / \(companion.deck.cards.count)"
                )
                .frame(maxWidth: .infinity).listRowBackground(Color.clear)
            }
            Section {
                if companion.busy { ProgressView("Syncing…") }
                if !companion.message.isEmpty { Text(companion.message).font(.callout) }
                if !companion.trusted {
                    Text(companion.linkHint).font(.footnote).foregroundStyle(.secondary)
                }
                if companion.conflict {
                    Button("Keep iPhone cards") { replace = true }
                        .disabled(!companion.trusted || companion.busy)
                        .confirmationDialog(
                            "Replace all watch cards with your iPhone edits?", isPresented: $replace,
                            titleVisibility: .visible
                        ) {
                            Button("Replace watch cards", role: .destructive) { companion.request("replace") }
                        }
                } else if companion.pending {
                    Button("Sync changes to watch") { companion.request("set") }
                        .disabled(!companion.trusted || companion.busy || companion.conflict)
                }
                Button(companion.pending ? "Discard edits and reload" : "Refresh from watch") {
                    if companion.pending { reload = true } else { companion.request("get") }
                }.disabled(!companion.trusted || companion.busy)
                    .confirmationDialog(
                        "Replace local edits with the watch deck?", isPresented: $reload,
                        titleVisibility: .visible
                    ) {
                        Button("Reload", role: .destructive) { companion.request("reload") }
                    }
            } header: {
                Text(companion.pending ? "Unsynced changes" : "Watch sync")
            }
            Section {
                ForEach(companion.deck.cards.indices, id: \.self) { i in
                    let card = companion.deck.cards[i]
                    HStack {
                        Button {
                            companion.edit { $0.selected = i }
                        } label: {
                            Image(systemName: companion.deck.selected == i ? "checkmark.circle.fill" : "circle")
                                .frame(width: 44, height: 44)
                        }.accessibilityLabel(
                            companion.deck.selected == i ? "Selected \(card.name)" : "Select \(card.name)")
                        Button {
                            editor = Editor(id: i, card: card)
                        } label: {
                            VStack(alignment: .leading) {
                                Text(card.name).foregroundStyle(.primary)
                                Text(card.url).font(.footnote).foregroundStyle(.secondary).lineLimit(2)
                            }.frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                        }.buttonStyle(.plain)
                        Menu {
                            Button("Edit") { editor = Editor(id: i, card: card) }
                            Button("Duplicate") { editor = Editor(id: companion.deck.cards.count, card: card) }
                                .disabled(companion.deck.cards.count >= 32)
                            Button("Move up") { companion.edit { $0.move(i, by: -1) } }.disabled(i == 0)
                            Button("Move down") { companion.edit { $0.move(i, by: 1) } }.disabled(
                                i + 1 == companion.deck.cards.count)
                        } label: {
                            Image(systemName: "ellipsis.circle").frame(width: 44, height: 44)
                        }.accessibilityLabel("Card actions")
                    }.buttonStyle(.borderless)
                }
                Button {
                    editor = Editor(id: companion.deck.cards.count, card: ShareCard())
                } label: {
                    Label("Add card", systemImage: "plus")
                }
                .disabled(companion.deck.cards.count >= 32 || bridge.pairedWatchName == nil)
            } header: {
                Text("My cards")
            } footer: {
                Text(
                    "Open NFC on your watch. Turn the bezel to change cards and hold the top edge near a phone. Changes here apply after you sync."
                )
            }.disabled(companion.busy)
        }.navigationTitle("NFC Share")
            .sheet(item: $editor) { item in
                CardEditor(index: item.id, card: item.card, original: companion.deck)
            }
    }
}

private struct CardEditor: View {
    @EnvironmentObject var companion: Companion
    @Environment(\.dismiss) var dismiss
    let index: Int
    @State var card: ShareCard
    let original: Deck
    @State private var remove = false
    var valid: Bool {
        !card.name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && card.name.unicodeScalars.count <= 48 && ShareCard.destination(card.url) != nil
    }

    var body: some View {
        NavigationStack {
            Form {
                OrbFace(card: card, position: "PREVIEW").frame(maxWidth: .infinity).listRowBackground(
                    Color.clear)
                Section {
                    TextField("Card name", text: $card.name)
                    TextField("URL, email or phone", text: $card.url).textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                } footer: {
                    if companion.deck != original {
                        Text("Cards changed. Close and reopen this editor.")
                    } else if !valid {
                        Text("Use a name up to 48 characters and a valid web address, email or phone number.")
                    }
                }
                if original.cards.count > 1 && index < original.cards.count {
                    Button("Delete card", role: .destructive) { remove = true }
                        .disabled(companion.busy || companion.deck != original)
                        .confirmationDialog(
                            "Delete this card?", isPresented: $remove, titleVisibility: .visible
                        ) {
                            Button("Delete", role: .destructive) {
                                guard !companion.busy, companion.deck == original else { return }
                                companion.edit { $0.remove(index) }
                                dismiss()
                            }
                        }
                }
            }.navigationTitle(index == original.cards.count ? "Add Card" : "Edit Card")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                    ToolbarItem(placement: .confirmationAction) {
                        Button("Save") {
                            guard let url = ShareCard.destination(card.url) else { return }
                            let item = ShareCard(
                                name: card.name.trimmingCharacters(in: .whitespacesAndNewlines), url: url)
                            companion.edit { deck in
                                if index == deck.cards.count {
                                    deck.cards.append(item)
                                } else {
                                    deck.cards[index] = item
                                }
                            }
                            dismiss()
                        }.disabled(!valid || companion.busy || companion.deck != original)
                    }
                }
        }
    }
}
