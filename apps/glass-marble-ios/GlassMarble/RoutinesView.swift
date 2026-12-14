import SwiftUI

/// Saved prompts on a schedule — the host's routines, shown in plain
/// language. Times follow this iPhone's time zone automatically.
struct ScheduledView: View {
    @EnvironmentObject private var store: MarbleStore
    @State private var editing: MarbleRoutine?
    @State private var adding = false

    var body: some View {
        List {
            Section {
                if store.routines.routines.isEmpty {
                    Text("Nothing scheduled. Add one to have Marble do something on a timer.")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                ForEach(store.routines.routines) { routine in
                    MarbleAdaptiveRow {
                        Button {
                            editing = routine
                        } label: {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(routine.title.isEmpty ? routine.prompt : routine.title)
                                    .font(.subheadline.weight(.semibold))
                                    .foregroundStyle(.primary)
                                    .lineLimit(2)
                                Text(routine.schedule.summary)
                                    .font(.footnote)
                                    .foregroundStyle(.secondary)
                                Text("\(ownerName(routine)) · \(routine.delivery.label)")
                                    .font(.footnote)
                                    .foregroundStyle(.secondary)
                                if let next = routine.nextRunLabel {
                                    Text(next)
                                        .font(.footnote)
                                        .foregroundStyle(.secondary)
                                }
                                if !routine.lastStatus.isEmpty {
                                    Text("Last run: \(routine.lastStatus.replacingOccurrences(of: "_", with: " "))")
                                        .font(.footnote)
                                        .foregroundStyle(.secondary)
                                }
                                if let missedRuns = routine.missedRuns, missedRuns > 0 {
                                    Text(missedRuns == 1 ? "1 missed run" : "\(missedRuns) missed runs")
                                        .font(.footnote)
                                        .foregroundStyle(.secondary)
                                }
                            }
                            .fixedSize(horizontal: false, vertical: true)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        Toggle("", isOn: enabledBinding(routine))
                            .labelsHidden()
                            .accessibilityLabel("Schedule enabled")
                    }
                    .swipeActions(edge: .trailing) {
                        Button("Delete", role: .destructive) {
                            Task { await store.remove(routine) }
                        }
                    }
                    .contextMenu {
                        Button("Run now") { Task { await store.run(routine) } }
                        Button("Delete", role: .destructive) {
                            Task { await store.remove(routine) }
                        }
                    }
                }
            }
            .marbleRowBackground()

            Section {
                Toggle("Don't run between", isOn: quietEnabled)
                if quietHours.enabled {
                    DatePicker("From", selection: quietStart, displayedComponents: .hourAndMinute)
                    DatePicker("To", selection: quietEnd, displayedComponents: .hourAndMinute)
                }
                Toggle("Run missed schedules after downtime", isOn: catchUp)
            } header: {
                Text("When schedules may run")
            } footer: {
                Text("Times follow this iPhone's time zone.")
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .marbleHostNotices()
        .navigationTitle("Scheduled")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button { adding = true } label: {
                    Image(systemName: "plus")
                }
                .accessibilityLabel("Add schedule")
            }
        }
        .sheet(isPresented: $adding) {
            NavigationStack { ScheduleEditor(routine: nil) }
                .marbleSheetSurface()
        }
        .sheet(item: $editing) { routine in
            NavigationStack { ScheduleEditor(routine: routine) }
                .marbleSheetSurface()
        }
        // Legacy daily schedules keep their timezone offset synchronized.
        .task { await store.useLocalRoutineTime() }
    }

    private var quietHours: MarbleQuietHours {
        store.routines.quietHours ?? .off
    }

    private func ownerName(_ routine: MarbleRoutine) -> String {
        if let marble = store.prism.marbles.first(where: { $0.id == routine.marbleId }) {
            return marble.name
        }
        return routine.marbleId == "marble" ? "Marble" : "Removed Marble"
    }

    private func enabledBinding(_ routine: MarbleRoutine) -> Binding<Bool> {
        Binding(
            get: { routine.enabled },
            set: { enabled in Task { await store.setRoutine(routine, enabled: enabled) } }
        )
    }

    private var quietEnabled: Binding<Bool> {
        Binding(
            get: { quietHours.enabled },
            set: { on in
                var quiet = quietHours
                quiet.enabled = on
                quiet.offsetMinutes = TimeZone.current.secondsFromGMT() / 60
                Task { await store.setRoutineQuiet(quiet) }
            }
        )
    }

    private var quietStart: Binding<Date> {
        quietTime(\.startMinute)
    }

    private var quietEnd: Binding<Date> {
        quietTime(\.endMinute)
    }

    private func quietTime(_ keyPath: WritableKeyPath<MarbleQuietHours, Int>) -> Binding<Date> {
        Binding(
            get: {
                Calendar.current.date(
                    bySettingHour: quietHours[keyPath: keyPath] / 60 % 24,
                    minute: quietHours[keyPath: keyPath] % 60,
                    second: 0,
                    of: Date()
                ) ?? Date()
            },
            set: { date in
                var quiet = quietHours
                let parts = Calendar.current.dateComponents([.hour, .minute], from: date)
                quiet[keyPath: keyPath] = (parts.hour ?? 0) * 60 + (parts.minute ?? 0)
                quiet.offsetMinutes = TimeZone.current.secondsFromGMT() / 60
                Task { await store.setRoutineQuiet(quiet) }
            }
        )
    }

    private var catchUp: Binding<Bool> {
        Binding(
            get: { store.routines.routines.allSatisfy { $0.catchUp != false } },
            set: { on in
                Task { await store.setAllRoutineCatchUp(on) }
            }
        )
    }
}

/// Add or edit one routine using the tagged interval/cron/once schedule
/// contract. An unknown legacy schedule remains visible so the person can
/// migrate it deliberately; new and edited schedules are tagged objects.
struct ScheduleEditor: View {
    var routine: MarbleRoutine?
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss

    @State private var title = ""
    @State private var prompt = ""
    @State private var marbleId = "marble"
    @State private var kind = Kind.interval
    @State private var intervalValue = 1
    @State private var intervalUnit = IntervalUnit.hours
    @State private var intervalStartEnabled = false
    @State private var intervalStartAt = Date().addingTimeInterval(3_600)
    @State private var intervalEndEnabled = false
    @State private var intervalEndAt = Date().addingTimeInterval(7 * 86_400)
    @State private var cronExpression = "0 9 * * *"
    @State private var cronTimezone = TimeZone.current.identifier
    @State private var onceRunAt = Date().addingTimeInterval(3_600)
    @State private var onceExpiresAt = Date().addingTimeInterval(2 * 3_600)
    @State private var legacySpec = ""
    @State private var deliveryMode = MarbleRoutineDelivery.onResult.mode
    @State private var catchUp = true
    @State private var loaded = false
    @State private var saving = false
    @State private var saveError: String?

    enum Kind: String, CaseIterable, Identifiable {
        case interval, cron, once, legacy

        var id: String { rawValue }

        var title: String {
            switch self {
            case .interval: "Repeating interval"
            case .cron: "Cron schedule"
            case .once: "Once"
            case .legacy: "Legacy host format"
            }
        }
    }

    enum IntervalUnit: String, CaseIterable, Identifiable {
        case seconds, minutes, hours, days

        var id: String { rawValue }
        var seconds: Int {
            switch self {
            case .seconds: 1
            case .minutes: 60
            case .hours: 3_600
            case .days: 86_400
            }
        }
        var range: ClosedRange<Int> {
            switch self {
            case .seconds: 60...3_600
            case .minutes: 1...1_440
            case .hours: 1...168
            case .days: 1...365
            }
        }

        func noun(_ value: Int) -> String {
            switch self {
            case .seconds: value == 1 ? "second" : "seconds"
            case .minutes: value == 1 ? "minute" : "minutes"
            case .hours: value == 1 ? "hour" : "hours"
            case .days: value == 1 ? "day" : "days"
            }
        }
    }

    private var availableKinds: [Kind] {
        kind == .legacy ? Kind.allCases : [.interval, .cron, .once]
    }

    private var agentName: String {
        if let marble = store.prism.marbles.first(where: { $0.id == marbleId }) {
            return marble.name
        }
        return marbleId == "marble" ? "Marble" : "Removed Marble"
    }

    private func valueMenu<Options: View>(
        _ title: LocalizedStringKey, value: String, @ViewBuilder options: @escaping () -> Options
    ) -> some View {
        MarbleAdaptiveRow {
            Text(title).frame(maxWidth: .infinity, alignment: .leading)
            Menu(content: options) {
                MarbleTrailingValue(value, showChevron: true)
            }
            .accessibilityLabel(Text(title))
            .accessibilityValue(value)
        }
    }

    var body: some View {
        Form {
            if let error = saveError {
                Section {
                    Label(error, systemImage: "exclamationmark.triangle")
                        .font(.footnote)
                        .foregroundStyle(MarbleTheme.problem)
                }
                .marbleRowBackground()
            }
            Section {
                TextField("Name (optional)", text: $title)
                TextField("What should Marble do each time?", text: $prompt, axis: .vertical)
                    .lineLimit(2...6)
            } footer: {
                if let promptError {
                    Text(promptError)
                }
            }
            .marbleRowBackground()

            Section {
                valueMenu("Repeat", value: kind.title) {
                    Picker("Repeat", selection: $kind) {
                        ForEach(availableKinds) { kind in
                            Text(kind.title).tag(kind)
                        }
                    }
                }
                scheduleFields
            } header: {
                Text("When")
            } footer: {
                Text(scheduleError ?? schedule.summary)
            }
            .marbleRowBackground()

            Section {
                valueMenu("For", value: agentName) {
                    Picker("For", selection: $marbleId) {
                        if store.prism.marbles.isEmpty {
                            Text("Marble").tag("marble")
                        } else {
                            ForEach(store.prism.marbles) { marble in
                                Text(marble.name).tag(marble.id)
                            }
                            if !store.prism.marbles.contains(where: { $0.id == marbleId }) {
                                Text("Removed Marble").tag(marbleId)
                            }
                        }
                    }
                }
            } footer: {
                Text(marbleError ?? "The routine runs as that Marble in its chat once it has one.")
            }
            .marbleRowBackground()

            Section {
                valueMenu("Post to chat", value: delivery.label) {
                    Picker("Post to chat", selection: $deliveryMode) {
                        Text("Only when there is a result").tag("on_result")
                        Text("After every run").tag("always")
                    }
                }
                Toggle("Run after downtime if a schedule was missed", isOn: $catchUp)
            } header: {
                Text("Result")
            } footer: {
                Text(deliveryMode == "on_result"
                    ? "Runs without a result stay out of chat but remain in this list and the host audit trail."
                    : "Marble posts after every run, including when there is no result.")
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .navigationTitle(routine == nil ? "Add schedule" : "Edit schedule")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .cancellationAction) {
                Button("Cancel") { dismiss() }
            }
            ToolbarItem(placement: .confirmationAction) {
                Button(saving ? "Saving…" : "Save") { save() }
                    .disabled(saving || !canSave)
            }
        }
        .onAppear(perform: load)
    }

    @ViewBuilder
    private var scheduleFields: some View {
        switch kind {
        case .interval:
            valueMenu("Every", value: intervalUnit.noun(intervalValue).capitalized) {
                Picker("Unit", selection: $intervalUnit) {
                    ForEach(IntervalUnit.allCases) { unit in
                        Text(unit.noun(2).capitalized).tag(unit)
                    }
                }
            }
            Stepper(
                "Every \(intervalValue) \(intervalUnit.noun(intervalValue))",
                value: $intervalValue,
                in: intervalUnit.range
            )
            Toggle("Schedule a start time", isOn: $intervalStartEnabled)
            if intervalStartEnabled {
                DatePicker("Starts", selection: $intervalStartAt, displayedComponents: [.date, .hourAndMinute])
            }
            Toggle("Stop repeating at a time", isOn: $intervalEndEnabled)
            if intervalEndEnabled {
                DatePicker("Stop after", selection: $intervalEndAt, displayedComponents: [.date, .hourAndMinute])
            }
        case .cron:
            TextField("minute hour day month weekday", text: $cronExpression)
                .font(.body.monospaced())
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
            TextField("Timezone", text: $cronTimezone)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
        case .once:
            DatePicker("Run at", selection: $onceRunAt, displayedComponents: [.date, .hourAndMinute])
                .onChange(of: onceRunAt) {
                    if onceExpiresAt <= onceRunAt {
                        onceExpiresAt = onceRunAt.addingTimeInterval(3_600)
                    }
                }
            DatePicker("Expires if not run by", selection: $onceExpiresAt, displayedComponents: [.date, .hourAndMinute])
        case .legacy:
            TextField("Host schedule", text: $legacySpec)
                .font(.body.monospaced())
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
        }
    }

    private var delivery: MarbleRoutineDelivery {
        deliveryMode == "on_result" ? .onResult : .always
    }

    private var intervalSeconds: Int {
        intervalValue * intervalUnit.seconds
    }

    private var schedule: MarbleRoutineSchedule {
        switch kind {
        case .interval:
            return .interval(
                everySeconds: intervalSeconds,
                startAt: intervalStartEnabled ? MarbleRoutineSchedule.milliseconds(intervalStartAt) : 0,
                endAt: intervalEndEnabled ? MarbleRoutineSchedule.milliseconds(intervalEndAt) : 0
            )
        case .cron:
            return .cron(
                expression: cronExpression.trimmingCharacters(in: .whitespacesAndNewlines),
                timezone: cronTimezone.trimmingCharacters(in: .whitespacesAndNewlines)
            )
        case .once:
            return .once(
                runAt: MarbleRoutineSchedule.milliseconds(onceRunAt),
                expiresAt: MarbleRoutineSchedule.milliseconds(onceExpiresAt)
            )
        case .legacy:
            return .legacy(legacySpec.trimmingCharacters(in: .whitespacesAndNewlines))
        }
    }

    private var promptError: String? {
        prompt.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? "Write what Marble should do."
            : nil
    }

    private var marbleError: String? {
        !store.prism.marbles.isEmpty && !store.prism.marbles.contains(where: { $0.id == marbleId })
            ? "Choose an existing Marble for this routine."
            : nil
    }

    private var scheduleError: String? {
        switch kind {
        case .interval:
            if intervalSeconds < 60 {
                return "Intervals can’t be shorter than one minute."
            }
            if intervalStartEnabled && intervalEndEnabled && intervalEndAt <= intervalStartAt {
                return "Choose a stop time after the start time."
            }
        case .cron:
            if !MarbleRoutineSchedule.isValidCronExpression(cronExpression) {
                return "Use exactly five cron fields: minute, hour, day of month, month, day of week."
            }
            if !MarbleRoutineSchedule.isValidCronTimezone(cronTimezone.trimmingCharacters(in: .whitespacesAndNewlines)) {
                return "Use “local” or an IANA timezone such as \(TimeZone.current.identifier)."
            }
        case .once:
            if onceExpiresAt <= onceRunAt {
                return "The expiry must be after the run time."
            }
        case .legacy:
            if legacySpec.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                return "The existing host schedule is empty."
            }
            return "This schedule format isn't supported anymore. Choose a repeating, cron, or one-time schedule to save changes."
        }
        return nil
    }

    private var canSave: Bool {
        promptError == nil && marbleError == nil && scheduleError == nil
    }

    private var marbleConversation: String? {
        if let routine, routine.marbleId == marbleId {
            return routine.conversationId
        }
        let conversation = store.prism.marbles.first { $0.id == marbleId }?.conversationId ?? ""
        return conversation.isEmpty ? nil : conversation
    }

    private func load() {
        guard !loaded else { return }
        loaded = true
        if let defaultMarble = store.prism.marbles.first(where: \.isDefault)?.id,
           marbleId == "marble" {
            marbleId = defaultMarble
        }
        guard let routine else { return }
        title = routine.title
        prompt = routine.prompt
        marbleId = routine.marbleId
        deliveryMode = routine.delivery.mode
        catchUp = routine.catchUp ?? true
        switch routine.schedule {
        case .interval(let everySeconds, let startAt, let endAt):
            kind = .interval
            intervalStartEnabled = startAt > 0
            if startAt > 0 {
                intervalStartAt = Date(timeIntervalSince1970: Double(startAt) / 1000)
            }
            loadInterval(everySeconds)
            intervalEndEnabled = endAt > 0
            if endAt > 0 {
                intervalEndAt = Date(timeIntervalSince1970: Double(endAt) / 1000)
            }
        case .cron(let expression, let timezone):
            kind = .cron
            cronExpression = expression
            cronTimezone = timezone
        case .once(let runAt, let expiresAt):
            kind = .once
            onceRunAt = Date(timeIntervalSince1970: Double(runAt) / 1000)
            onceExpiresAt = expiresAt > 0
                ? Date(timeIntervalSince1970: Double(expiresAt) / 1000)
                : onceRunAt.addingTimeInterval(3_600)
        case .legacy(let spec):
            kind = .legacy
            legacySpec = spec
        }
    }

    private func loadInterval(_ seconds: Int) {
        if seconds % 86_400 == 0 {
            intervalUnit = .days
            intervalValue = max(1, seconds / 86_400)
        } else if seconds % 3_600 == 0 {
            intervalUnit = .hours
            intervalValue = max(1, seconds / 3_600)
        } else if seconds % 60 == 0 {
            intervalUnit = .minutes
            intervalValue = max(1, seconds / 60)
        } else {
            intervalUnit = .seconds
            intervalValue = max(60, seconds)
        }
    }

    private func save() {
        guard canSave, !saving else { return }
        saving = true
        saveError = nil
        let marble = marbleId
        let conversation = marbleConversation
        let trimmedTitle = title
        let trimmedPrompt = prompt
        let selectedSchedule = schedule
        let selectedDelivery = delivery
        let selectedCatchUp = catchUp
        Task {
            let succeeded: Bool
            if let routine {
                succeeded = await store.updateRoutine(
                    routine,
                    marbleId: marble,
                    title: trimmedTitle,
                    prompt: trimmedPrompt,
                    schedule: selectedSchedule,
                    delivery: selectedDelivery,
                    catchUp: selectedCatchUp,
                    conversationId: conversation
                )
            } else {
                succeeded = await store.addRoutine(
                    marbleId: marble,
                    title: trimmedTitle,
                    prompt: trimmedPrompt,
                    schedule: selectedSchedule,
                    delivery: selectedDelivery,
                    catchUp: selectedCatchUp,
                    conversationId: conversation
                )
            }
            saving = false
            if succeeded {
                dismiss()
            } else {
                saveError = store.errorMessage ?? "Couldn’t save that schedule. Try again."
            }
        }
    }
}
