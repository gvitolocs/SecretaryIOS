import SwiftUI

/// Mail through LuciMail. The Secretary sign-in is the only login on this phone.
struct MailView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        let store = app.mail
        List {
            if let error = store.loadError, store.readable.isEmpty {
                Section { Text(error).foregroundStyle(.secondary) }
            }
            if store.hasLoaded, store.readable.isEmpty, store.loadError == nil {
                Section {
                    ContentUnavailableView(
                        "No mailbox yet",
                        systemImage: "envelope",
                        description: Text("Add an address on the LuciMail desk. This phone stays signed in with Secretary.")
                    )
                }
            }
            ForEach(store.readable) { account in
                NavigationLink {
                    MailInboxView(account: account)
                } label: {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(account.address).font(.body)
                        Text(account.canSend ? "Can send" : "Read only")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
                .accessibilityIdentifier("mailAccount-\(account.address)")
            }
            if store.isLoading, !store.hasLoaded {
                Section { ProgressView().frame(maxWidth: .infinity) }
            }
        }
        .lucinaList()
        .navigationTitle("Mail")
        .refreshable { await store.load() }
        .task { await store.load() }
    }
}

private struct MailInboxView: View {
    @Environment(AppModel.self) private var app
    let account: MailAccount
    @State private var messages: [MailMessage] = []
    @State private var error: String?
    @State private var loading = true
    @State private var composing = false

    var body: some View {
        List {
            if let error, messages.isEmpty {
                Section { Text(error).foregroundStyle(.secondary) }
            }
            if !loading, messages.isEmpty, error == nil {
                Section { Text("The inbox is empty.").foregroundStyle(.secondary) }
            }
            ForEach(messages) { message in
                NavigationLink {
                    MailMessageView(account: account, message: message)
                } label: {
                    let sender = MailFormatting.sender(from: message.from)
                    let who = sender.display.isEmpty ? "(no sender)" : sender.display
                    VStack(alignment: .leading, spacing: 2) {
                        Text(message.subject.isEmpty ? "(no subject)" : message.subject)
                            .font(.body)
                            .lineLimit(2)
                        Text(who + " · " + MailFormatting.conciseDate(from: message.date))
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                }
            }
            if loading, messages.isEmpty {
                Section { ProgressView().frame(maxWidth: .infinity) }
            }
        }
        .lucinaList()
        .navigationTitle(account.address)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if account.canSend {
                ToolbarItem(placement: .topBarTrailing) {
                    Button { composing = true } label: { Image(systemName: "square.and.pencil") }
                        .accessibilityLabel("New message")
                }
            }
        }
        .refreshable { await load() }
        .task { await load() }
        .sheet(isPresented: $composing) {
            MailComposeView(account: account)
        }
    }

    private func load() async {
        guard let api = app.client.accessKey?.isEmpty == false ? MailAPI(client: app.client) : nil else { return }
        loading = messages.isEmpty
        defer { loading = false }
        do {
            messages = try await api.list(account: account.address).messages
            error = nil
        } catch {
            self.error = (error as? APIError)?.userMessage ?? String(localized: "Couldn't load this inbox.")
        }
    }
}

private struct MailMessageView: View {
    let account: MailAccount
    let message: MailMessage
    @State private var detail: MailBody?
    @State private var error: String?
    /// The web view reports the height its page needs; a fixed frame inside a ScrollView clips it.
    @State private var bodyHeight: CGFloat = 320

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 12) {
                header
                Divider()
                content
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding()
        }
        .navigationBarTitleDisplayMode(.inline)
        .task { await load() }
    }

    private var header: some View {
        let sender = MailFormatting.sender(from: message.from)
        return VStack(alignment: .leading, spacing: 4) {
            Text(message.subject.isEmpty ? "(no subject)" : message.subject)
                .font(.title3.weight(.semibold))
            VStack(alignment: .leading, spacing: 1) {
                if !sender.display.isEmpty {
                    Text(sender.display).font(.subheadline)
                }
                if !sender.address.isEmpty, sender.address != sender.display {
                    Text(sender.address)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .textSelection(.enabled)
                }
            }
            Text(MailFormatting.fullDate(from: message.date))
                .font(.footnote)
                .foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder private var content: some View {
        if let error {
            Text(error).foregroundStyle(.secondary)
        } else if let detail {
            if MailBodyRenderer.isHTML(html: detail.html, text: detail.text) {
                MailBodyWebView(
                    document: MailBodyRenderer.document(forHTML: detail.html ?? detail.text),
                    onHeight: { bodyHeight = $0 }
                )
                .frame(maxWidth: .infinity)
                .frame(height: bodyHeight)
                .accessibilityIdentifier("mailBody")
            } else {
                Text(MailBodyRenderer.attributed(detail.text))
                    .font(.body)
                    .lineSpacing(4)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("mailBody")
            }
        } else {
            ProgressView().frame(maxWidth: .infinity)
        }
    }

    private func load() async {
        do {
            detail = try await MailAPI(client: AppModel.shared.client).read(account: account.address, uid: message.uid)
            error = nil
        } catch {
            self.error = (error as? APIError)?.userMessage ?? String(localized: "Couldn't open this message.")
        }
    }
}

private struct MailComposeView: View {
    @Environment(\.dismiss) private var dismiss
    let account: MailAccount
    @State private var to = ""
    @State private var subject = ""
    @State private var text = ""
    @State private var sending = false
    @State private var error: String?

    var body: some View {
        NavigationStack {
            Form {
                TextField("To", text: $to)
                    .textInputAutocapitalization(.never)
                    .keyboardType(.emailAddress)
                TextField("Subject", text: $subject)
                TextField("Message", text: $text, axis: .vertical)
                    .lineLimit(6...16)
                if let error { Text(error).foregroundStyle(.secondary) }
            }
            .navigationTitle("New message")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Send") { Task { await send() } }
                        .disabled(sending || to.trimmingCharacters(in: .whitespaces).isEmpty || text.trimmingCharacters(in: .whitespaces).isEmpty)
                }
            }
        }
    }

    private func send() async {
        sending = true
        defer { sending = false }
        do {
            try await MailAPI(client: AppModel.shared.client).send(MailSendRequest(
                to: to.trimmingCharacters(in: .whitespaces),
                subject: subject.trimmingCharacters(in: .whitespaces),
                text: text,
                account: account.address
            ))
            dismiss()
        } catch {
            self.error = (error as? APIError)?.userMessage ?? String(localized: "Couldn't send.")
        }
    }
}
