import SwiftUI

// MARK: the background tasks as the core makes them (thinkterm_agent_chat::view::TasksView)

/// What the line at the chat's end says: what the chat page watches of the
/// tasks (`ChatFeed.tasksShown`), which changes far less often than they do.
struct TasksLineShown: Equatable {
    var label: String
    var running: Int
}

/// The line at the chat's end that opens the background tasks.
struct ChatTasksLine: Decodable, Equatable {
    var label: String
    /// How many have not ended: the line's spinner.
    var running: Int
    /// Changes with any of them: the sheet reads them again.
    var revision: UInt64
}

/// "chat_tasks": the line alone, when only the background tasks changed.
struct ChatTasksPublished: Decodable {
    var subscription: UInt64?
    var pane: Int
    var binding: String?
    var revision: UInt64
    var tasks: ChatTasksLine?
}

struct TasksPage: Decodable {
    var title: String
    /// Something goes on: its times change by the second.
    var live: Bool
    var groups: [TaskRunGroup]
    var empty: String
    var phases_heading: String
    var agent_heading: String
    var tokens_heading: String
    var time_heading: String
    var result_heading: String
    var error_heading: String
    var revision: UInt64
}

/// "dreamer" (the Live Agent's Dreamer), "running" or "finished". Not
/// `TaskGroup`: that is Swift's own.
struct TaskRunGroup: Decodable, Identifiable {
    var id: String
    var label: String
    var open: Bool
    var runs: [TaskRunCard]
}

struct TaskRunCard: Decodable, Identifiable {
    var id: String
    var name: String
    var state: String
    var state_label: String
    var kind: String
    var elapsed: String
    var agents: String
    var tokens: String?
    var description: String
    var result: String?
    var error: String?
    var phases: [TaskPhase]
}

struct TaskPhase: Decodable, Identifiable {
    var id: String
    var title: String
    var detail: String?
    /// "7/21".
    var count: String
    var open: Bool
    /// Each agent's status, in order: the row of squares.
    var cells: [String]
    var agents: [TaskAgentRow]
}

/// One agent of a run. In the sheet's list, only what its row shows -- the
/// rest is left out, not sent empty; on its own page (`TaskAgentDetail`),
/// all of it.
struct TaskAgentRow: Decodable, Identifiable {
    var index: Int
    var label: String
    var state: String
    var state_label: String
    var tokens: String
    var time: String
    var facts: [ChatStat]
    var result: String?
    var error: String?
    var id: Int { index }

    private enum CodingKeys: String, CodingKey {
        case index, label, state, state_label, tokens, time, facts, result, error
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        index = try c.decode(Int.self, forKey: .index)
        label = try c.decode(String.self, forKey: .label)
        state = try c.decode(String.self, forKey: .state)
        state_label = try c.decode(String.self, forKey: .state_label)
        tokens = try c.decode(String.self, forKey: .tokens)
        time = try c.decode(String.self, forKey: .time)
        facts = try c.decodeIfPresent([ChatStat].self, forKey: .facts) ?? []
        result = try c.decodeIfPresent(String.self, forKey: .result)
        error = try c.decodeIfPresent(String.self, forKey: .error)
    }
}

/// One agent on its own page (`view("task_agent:…")`): its row with all of
/// what the list leaves out; `live` while its time goes on.
struct TaskAgentDetail: Decodable {
    var agent: TaskAgentRow
    var live: Bool
}

/// The colours a status is shown in: the same on Android
/// (`TaskColors` in ChatTasks.kt).
enum TaskColors {
    static let running = Color(red: 0.25, green: 0.52, blue: 0.96)
    static let paused = Color(red: 1.0, green: 0.62, blue: 0.04)
    static let done = Color(red: 0.19, green: 0.82, blue: 0.35)
    static let failed = Color(red: 1.0, green: 0.41, blue: 0.38)

    /// A run's dot.
    static func dot(_ state: String) -> Color {
        switch state {
        case "running": return running
        case "paused": return paused
        case "completed": return done
        case "failed": return failed
        default: return .secondary
        }
    }
}

/// One agent's square: an outline while it waits, filled once it works
/// or ended.
struct TaskCell: View {
    let state: String

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 3, style: .continuous)
        switch state {
        case "waiting": shape.strokeBorder(Color.secondary.opacity(0.6), lineWidth: 1)
        case "running": shape.fill(TaskColors.running)
        case "failed": shape.fill(TaskColors.failed)
        case "skipped", "stopped": shape.fill(Color.secondary.opacity(0.25))
        default: shape.fill(Color.secondary.opacity(0.55))
        }
    }
}

/// The background tasks' line, at the very end of the chat: a tap raises
/// them all (`TasksSheet`).
struct TasksLineView: View {
    let line: TasksLineShown
    let open: () -> Void

    var body: some View {
        Button(action: open) {
            HStack(spacing: 6) {
                if line.running > 0 {
                    ProgressView().controlSize(.mini)
                }
                Text(line.label)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                DesktopIcon(name: "chevron-right", size: 12)
                    .foregroundColor(.secondary)
                Spacer(minLength: 0)
            }
            .frame(minHeight: 32)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}

/// An agent picked in the sheet, for its own page.
private struct TaskAgentPick: Hashable {
    let run: String
    let index: Int
}

/// Every background task of the agent, risen from the bottom: the runs
/// going on, then those that ended, each with its phases and the agents in
/// each; an agent tapped opens on its own page. What is on show -- the
/// list, or that page -- is read from the core as it opens and as the
/// tasks change, or each second while something works, which takes the
/// changes in too: once a second, not twice. What is not on show is not
/// read.
struct TasksSheet: View {
    let model: TerminalModel
    /// The tasks' revision: all the sheet watches of the chat.
    @ObservedObject var revision: TerminalModel.TasksRevision
    @State private var page: TasksPage?
    /// The agent pages on show over the list.
    @State private var path: [TaskAgentPick] = []
    /// Groups and phases the person opened or shut, by id, over how the
    /// core says each starts.
    @State private var turned: [String: Bool] = [:]

    var body: some View {
        NavigationStack(path: $path) {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 12) {
                    if let page {
                        if page.groups.isEmpty {
                            Text(page.empty)
                                .foregroundStyle(.secondary)
                                .frame(maxWidth: .infinity)
                                .padding(.top, 40)
                        }
                        ForEach(page.groups) { group in
                            groupView(group, page)
                        }
                    }
                }
                .padding(16)
            }
            .background(Color(.systemGroupedBackground))
            .navigationTitle(page?.title ?? "")
            .navigationBarTitleDisplayMode(.inline)
            .navigationDestination(for: TaskAgentPick.self) { pick in
                if let page {
                    TaskAgentPage(model: model, revision: revision, pick: pick, page: page)
                }
            }
        }
        // The list, while it is on show: at once as it comes back from an
        // agent's page, as the tasks change while nothing ticks, and each
        // second while something works.
        .task(id: path.isEmpty) { if path.isEmpty { load() } }
        .task(id: revision.value) { if path.isEmpty, page?.live != true { load() } }
        .task(id: path.isEmpty && page?.live == true) {
            guard path.isEmpty, page?.live == true else { return }
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(1))
                if Task.isCancelled { return }
                load()
            }
        }
    }

    private func load() {
        page = model.tasksPage()
    }

    @ViewBuilder
    private func groupView(_ group: TaskRunGroup, _ page: TasksPage) -> some View {
        let open = turned[group.id] ?? group.open
        Button {
            turned[group.id] = !open
        } label: {
            HStack(spacing: 6) {
                Text(group.label)
                    .font(.subheadline.weight(.medium))
                Image(systemName: "chevron.down")
                    .font(.system(size: 11, weight: .semibold))
                    .rotationEffect(.degrees(open ? 0 : -90))
                Spacer(minLength: 0)
            }
            .foregroundStyle(.secondary)
            .frame(minHeight: 32)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        if open {
            ForEach(group.runs) { run in
                runCard(run, page)
            }
        }
    }

    private func runCard(_ run: TaskRunCard, _ page: TasksPage) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Circle()
                    .fill(TaskColors.dot(run.state))
                    .frame(width: 9, height: 9)
                Text(run.name)
                    .font(.headline)
                    .lineLimit(2)
            }
            HStack(spacing: 12) {
                Text(run.kind)
                Text(run.elapsed).foregroundStyle(.secondary).monospacedDigit()
                if run.state != "running" {
                    Text(run.state_label).foregroundStyle(.secondary)
                }
            }
            .font(.subheadline)
            HStack(spacing: 12) {
                Text(run.agents)
                if let tokens = run.tokens { Text(tokens) }
            }
            .font(.subheadline)
            if !run.description.isEmpty {
                Text(run.description)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            }
            if let error = run.error {
                Text(error)
                    .font(.footnote)
                    .foregroundStyle(TaskColors.failed)
                    .textSelection(.enabled)
            }
            if let result = run.result {
                Text(result)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .lineLimit(8)
                    .textSelection(.enabled)
            }
            if !run.phases.isEmpty {
                Text(page.phases_heading)
                    .font(.subheadline.weight(.semibold))
                    .padding(.top, 4)
                ForEach(run.phases) { phase in
                    phaseView(run, phase, page)
                }
            }
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
    }

    @ViewBuilder
    private func phaseView(_ run: TaskRunCard, _ phase: TaskPhase, _ page: TasksPage) -> some View {
        let key = "\(run.id)/\(phase.id)"
        let open = turned[key] ?? phase.open
        Button {
            turned[key] = !open
        } label: {
            HStack(spacing: 8) {
                Text(phase.title).font(.body)
                Spacer(minLength: 8)
                Text(phase.count).foregroundStyle(.secondary).monospacedDigit()
                Image(systemName: "chevron.right")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(.secondary)
                    .rotationEffect(.degrees(open && !phase.agents.isEmpty ? 90 : 0))
            }
            .frame(minHeight: 30)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(phase.agents.isEmpty)
        if let detail = phase.detail {
            Text(detail).font(.caption).foregroundStyle(.secondary)
        }
        if !phase.cells.isEmpty {
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 14, maximum: 14), spacing: 4)], alignment: .leading, spacing: 4) {
                ForEach(Array(phase.cells.enumerated()), id: \.offset) { _, state in
                    TaskCell(state: state).frame(width: 14, height: 14)
                }
            }
        }
        if open && !phase.agents.isEmpty {
            agentRow(page.agent_heading, page.tokens_heading, page.time_heading)
                .font(.footnote)
                .foregroundStyle(.secondary)
                .padding(.top, 2)
            ForEach(phase.agents) { agent in
                NavigationLink(value: TaskAgentPick(run: run.id, index: agent.index)) {
                    agentRow(agent.label, agent.tokens, agent.time)
                        .font(.subheadline)
                        .foregroundStyle(agent.state == "failed" ? TaskColors.failed : .primary)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
        }
    }

    private func agentRow(_ label: String, _ tokens: String, _ time: String) -> some View {
        HStack(spacing: 8) {
            Text(label)
                .lineLimit(1)
                .truncationMode(.tail)
                .frame(maxWidth: .infinity, alignment: .leading)
            Text(tokens)
                .monospacedDigit()
                .frame(width: 56, alignment: .trailing)
            Text(time)
                .monospacedDigit()
                .frame(width: 76, alignment: .trailing)
        }
    }
}

/// One agent of a run, on its own page: how it stands, what is known of
/// it, and what it came to. Read from the core
/// itself, as the sheet's list is: as the tasks change, or each second
/// while it works.
private struct TaskAgentPage: View {
    let model: TerminalModel
    @ObservedObject var revision: TerminalModel.TasksRevision
    let pick: TaskAgentPick
    /// The list's page, for its headings.
    let page: TasksPage
    @State private var detail: TaskAgentDetail?

    var body: some View {
        List {
            if let agent = detail?.agent {
                sections(agent)
            }
        }
        .navigationTitle(detail?.agent.label ?? "")
        .navigationBarTitleDisplayMode(.inline)
        .task(id: revision.value) { if detail?.live != true { load() } }
        .task(id: detail?.live == true) {
            guard detail?.live == true else { return }
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(1))
                if Task.isCancelled { return }
                load()
            }
        }
    }

    private func load() {
        detail = model.taskAgentPage(run: pick.run, index: pick.index)
    }

    @ViewBuilder
    private func sections(_ agent: TaskAgentRow) -> some View {
        Section {
            HStack(spacing: 8) {
                TaskCell(state: agent.state).frame(width: 12, height: 12)
                Text(agent.state_label)
            }
            if !agent.tokens.isEmpty {
                LabeledContent(page.tokens_heading, value: agent.tokens)
            }
            if !agent.time.isEmpty {
                LabeledContent(page.time_heading, value: agent.time)
            }
            ForEach(agent.facts) { fact in
                if fact.value.isEmpty { Text(fact.label) } else { LabeledContent(fact.label, value: fact.value) }
            }
        }
        if let error = agent.error {
            Section(page.error_heading) {
                Text(error).foregroundStyle(TaskColors.failed).textSelection(.enabled)
            }
        }
        if let result = agent.result {
            Section(page.result_heading) {
                Text(result).textSelection(.enabled)
            }
        }
    }
}
