//! Council orchestration inside the Prism pool.
//!
//! The durable object and artifact validation live in `crate::council`; this
//! module owns the multi-engine phase machine, the one visible inline card,
//! structured tool mutation, cancellation, deadlines, and restart recovery.

use super::{GroupTurn, MARBLE_ENGINES, PrismMarble, PrismPool};
use crate::council::{self, Council, CouncilBudget, MAX_COUNCIL_MEMBERS};
use crate::state::{ProductState, TaskRecord, TranscriptEntry};
use crate::tools::ToolOutcome;
use crate::worker::now_millis;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const COUNCIL_CARD_PREFIX: &str = "council-card-";
const DEADLINE_TICK: Duration = Duration::from_millis(200);

/// Remaining wall-clock budget from the durable creation timestamp. Restarting
/// the host must not hand an old council a fresh full deadline.
fn council_deadline_remaining(council: &Council, now: u64) -> Option<Duration> {
    let deadline_at = council
        .created_at
        .saturating_add(council.budget.deadline_ms);
    (now < deadline_at).then(|| Duration::from_millis(deadline_at - now))
}

/// Hidden member sessions for one council. The synthetic id is deliberately
/// not a visible thread id: member drafts stay out of Everyone while the one
/// council card carries the public artifact.
fn council_session_thread(id: &str) -> String {
    format!("council-thread-{id}")
}

/// Cheap critique/vote passes use a sibling lane rather than the member's
/// proposal lane. That keeps a premium model already bound to the main hidden
/// session from leaking into judgment passes whose baseline is the host model.
fn cheap_council_session_thread(id: &str) -> String {
    format!("{}-cheap", council_session_thread(id))
}

fn card_entry_id(id: &str) -> String {
    format!("{COUNCIL_CARD_PREFIX}{id}")
}

fn marble(state: &ProductState, id: &str) -> Option<PrismMarble> {
    if id == "marble" {
        Some(state.prism.default_marble())
    } else {
        state.prism.get(id).cloned()
    }
}

fn marble_name(state: &ProductState, id: &str) -> String {
    marble(state, id)
        .map(|marble| marble.name)
        .unwrap_or_else(|| id.into())
}

/// Insert or update the one public inline card. Member turn output is not
/// mirrored; this row is the complete owner-facing council surface.
fn upsert_council_card(state: &mut ProductState, council: &Council) {
    let conversation_id = state
        .threads
        .iter()
        .find(|thread| thread.id == council.thread_id)
        .map(|thread| thread.conversation_id.clone())
        .unwrap_or_else(|| crate::everyone::EVERYONE_CONVERSATION.into());
    let speaker_name = marble_name(state, &council.chair);
    let finished = matches!(council.phase.as_str(), "done" | "cancelled");
    let id = card_entry_id(&council.id);
    let text = council.question.clone();
    let body = council
        .decision
        .as_ref()
        .map(|decision| decision.text.clone())
        .unwrap_or_else(|| format!("Council phase: {}", council.phase));
    if let Some(entry) = state.transcript.iter_mut().find(|entry| entry.id == id) {
        entry.text = text;
        entry.status = Some(council.phase.clone());
        entry.body = Some(body);
        entry.payload = json!({"council": council.document()});
        entry.resolved_at = finished.then_some(council.finished_at);
    } else {
        state.push_transcript(TranscriptEntry {
            id,
            conversation_id,
            kind: "council".into(),
            text,
            thread_id: Some(council.thread_id.clone()),
            speaker: council.chair.clone(),
            speaker_name,
            status: Some(council.phase.clone()),
            title: Some("Council".into()),
            body: Some(body),
            created_at: Some(council.created_at),
            resolved_at: finished.then_some(council.finished_at),
            at: council.updated_at,
            payload: json!({"council": council.document()}),
            ..Default::default()
        });
    }
    state.refresh_thread(&council.thread_id);
}

fn valid_members(state: &ProductState, members: &[String]) -> Result<Vec<String>, String> {
    let mut clean = Vec::new();
    for member in members {
        let id = member.trim();
        if id.is_empty() {
            continue;
        }
        if marble(state, id).is_none() {
            return Err(format!("unknown council member {id}"));
        }
        if !clean.iter().any(|existing| existing == id) {
            clean.push(id.to_owned());
        }
        if clean.len() >= MAX_COUNCIL_MEMBERS {
            break;
        }
    }
    if clean.len() < 2 {
        return Err("a council needs at least two available members".into());
    }
    Ok(clean)
}

fn default_members(state: &ProductState) -> Vec<String> {
    let mut members = Vec::new();
    for id in ["lead", "researcher", "reviewer"] {
        if marble(state, id).is_some() {
            members.push(id.to_owned());
        }
    }
    if members.len() < 2 {
        for agent in &state.prism.marbles {
            if !members.iter().any(|id| id == &agent.id) {
                members.push(agent.id.clone());
            }
            if members.len() >= 3 {
                break;
            }
        }
    }
    members
}

fn parse_members(value: Option<&Value>) -> Result<Vec<String>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let Some(items) = value.as_array() else {
        return Err("members must be an array of Marble ids".into());
    };
    items
        .iter()
        .take(MAX_COUNCIL_MEMBERS)
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| "members must be an array of Marble ids".to_string())
        })
        .collect()
}

fn scoped_council_thread(state: &ProductState, scope: &crate::tools::ToolScope) -> Option<String> {
    state
        .task_threads
        .get(&scope.task_id)
        .cloned()
        .or_else(|| crate::everyone::scoped_thread(&scope.conversation_id).map(str::to_owned))
}

struct CouncilTurn {
    agent: PrismMarble,
    context: String,
    instruction: String,
    cheap: bool,
}

fn artifact_json(council: &Council) -> String {
    json!({
        "question": council.question,
        "proposals": council.proposals,
        "critiques": council.critiques,
        "votes": council.votes,
        "voteTally": council.vote_tally(),
        "budget": council.budget,
        "spent": council.spent,
    })
    .to_string()
}

fn designated_critic_in_members<'a>(chair: &'a str, members: &'a [String]) -> &'a str {
    if members.iter().any(|id| id == "reviewer") {
        return "reviewer";
    }
    if members.iter().any(|id| id == chair) {
        return chair;
    }
    members.first().map(String::as_str).unwrap_or("")
}

fn designated_critic(council: &Council) -> &str {
    designated_critic_in_members(&council.chair, &council.members)
}

fn base_rules(council: &Council, tool: &str) -> String {
    format!(
        "You are serving on council {}. Question: {}\nBudget visible to the chair: {} of {} turns, {} of {} tokens spent. Work only on this judgment call. Use the structured tool {tool} with council=\"{}\"; do not use marble.ask, handoff, delegation, or a plain-text vote. Keep artifacts concise, evidence-based, and free of credentials. After the required tool call, end with at most one sentence of hidden working notes.",
        council.id,
        council.question,
        council.spent.turns,
        council.budget.max_turns,
        council.spent.total_tokens,
        council.budget.max_tokens,
        council.id,
    )
}

fn council_turns(state: &ProductState, council: &Council, phase: &str) -> Vec<CouncilTurn> {
    let mut turns = Vec::new();
    let turn_for = |id: &str, context: String, instruction: String, cheap: bool| {
        marble(state, id).map(|agent| CouncilTurn {
            agent,
            context,
            instruction,
            cheap,
        })
    };
    match phase {
        "propose" => {
            for member in &council.members {
                if council
                    .proposals
                    .iter()
                    .any(|proposal| proposal.marble == member.as_str())
                {
                    continue;
                }
                let context = format!(
                    "{}\n\nPhase: propose. Offer the best distinct answer you can support. Evidence refs may name transcript entries, files, URLs, or prior facts; do not invent them.",
                    base_rules(council, crate::tools::COUNCIL_PROPOSE)
                );
                if let Some(turn) = turn_for(
                    member,
                    context,
                    "Call glass.council.propose exactly once for this council.".into(),
                    false,
                ) {
                    turns.push(turn);
                }
            }
        }
        "critique" => {
            if !council.critiques.is_empty() {
                return turns;
            }
            let critic = designated_critic(council);
            let proposals = json!(council.proposals).to_string();
            let context = format!(
                "{}\n\nPhase: critique. Proposals are zero-indexed as JSON: {proposals}. Critique every material weakness. Call glass.council.critique once for each proposal that needs criticism; use severity high only for a risk that should change the decision. If a proposal is sound, do not manufacture a critique.",
                base_rules(council, crate::tools::COUNCIL_CRITIQUE)
            );
            if let Some(turn) = turn_for(
                critic,
                context,
                "Critique the proposals with structured glass.council.critique calls.".into(),
                true,
            ) {
                turns.push(turn);
            }
        }
        "revise" => {
            for proposal in &council.proposals {
                if proposal.revised {
                    continue;
                }
                let critiques = council
                    .critiques
                    .iter()
                    .filter(|critique| {
                        council
                            .proposals
                            .get(critique.target_proposal)
                            .is_some_and(|target| target.marble == proposal.marble)
                    })
                    .collect::<Vec<_>>();
                let index = council
                    .proposals
                    .iter()
                    .position(|candidate| candidate.marble == proposal.marble)
                    .unwrap_or(0);
                let context = format!(
                    "{}\n\nPhase: revise. Your proposal index is {index}; current proposal and critiques aimed at it: {}. You may revise once. Call glass.council.propose only if the critique changes your answer; otherwise reply exactly [[PASS]].",
                    base_rules(council, crate::tools::COUNCIL_PROPOSE),
                    json!({"proposal": proposal, "critiques": critiques}),
                );
                if let Some(turn) = turn_for(
                    &proposal.marble,
                    context,
                    "Revise once if warranted, otherwise pass.".into(),
                    false,
                ) {
                    turns.push(turn);
                }
            }
        }
        "vote" => {
            let artifacts = artifact_json(council);
            for member in &council.members {
                if council
                    .votes
                    .iter()
                    .any(|vote| vote.marble == member.as_str())
                {
                    continue;
                }
                let context = format!(
                    "{}\n\nPhase: vote. Proposals are zero-indexed. Consider critiques and confidence, not seniority. Council artifacts: {artifacts}. Call glass.council.vote exactly once.",
                    base_rules(council, crate::tools::COUNCIL_VOTE)
                );
                if let Some(turn) = turn_for(
                    member,
                    context,
                    "Cast exactly one structured council vote.".into(),
                    true,
                ) {
                    turns.push(turn);
                }
            }
        }
        "synthesize" => {
            let artifacts = artifact_json(council);
            let context = format!(
                "{}\n\nPhase: synthesize. You are the chair. Weigh the vote tally, confidence, critique severity, cost already spent, and uncertainty. Record material disagreement in dissent rather than erasing it. Council artifacts: {artifacts}. Call glass.council.decide exactly once. After recording it, continue the decided work in this turn when no owner confirmation is required; money, send-as-user, and destructive/delete actions must remain behind normal owner approval instead of being executed merely because the council chose them.",
                base_rules(council, crate::tools::COUNCIL_DECIDE)
            );
            if let Some(turn) = turn_for(
                &council.chair,
                context,
                "Synthesize and record the council decision.".into(),
                false,
            ) {
                turns.push(turn);
            }
        }
        _ => {}
    }
    turns
}

/// Whether one phase reached the artifact contract after a wave. Critique and
/// revision are deliberately reply-aware: a sound proposal can legitimately
/// receive no critique, and `[[PASS]]` is a revision answer rather than an
/// artifact. Proposals, votes, and the decision are strict structured objects.
fn council_phase_complete(
    council: &Council,
    phase: &str,
    turns: &[CouncilTurn],
    replies: &[Option<crate::MarbleReply>],
) -> bool {
    let answered = turns
        .iter()
        .zip(replies.iter())
        .filter(|(_, reply)| reply.as_ref().is_some_and(|reply| !reply.cancelled))
        .map(|(turn, _)| turn.agent.id.as_str())
        .collect::<std::collections::HashSet<_>>();
    match phase {
        "propose" => council.members.iter().all(|member| {
            council
                .proposals
                .iter()
                .any(|proposal| proposal.marble == member.as_str())
        }),
        "critique" => answered.contains(designated_critic(council)),
        "revise" => council
            .proposals
            .iter()
            .all(|proposal| proposal.revised || answered.contains(proposal.marble.as_str())),
        "vote" => council.members.iter().all(|member| {
            council
                .votes
                .iter()
                .any(|vote| vote.marble == member.as_str())
        }),
        "synthesize" => council.decision.is_some(),
        _ => true,
    }
}

fn retry_allowance_exhausted_incomplete(attempts: u8, last_wave_complete: bool) -> bool {
    attempts >= 2 && !last_wave_complete
}

impl PrismPool {
    fn council_snapshot(&self, id: &str) -> Option<Council> {
        self.lock_state()
            .councils
            .iter()
            .find(|council| council.id == id)
            .cloned()
    }

    /// Mutate one council, keep its inline card in lockstep, persist, and
    /// publish the complete object. Artifact validation lives in the data
    /// module, so tool/API/orchestrator paths share one contract.
    fn mutate_council(
        &self,
        id: &str,
        mutate: impl FnOnce(&mut Council, u64) -> Result<(), String>,
    ) -> Result<Council, String> {
        let now = now_millis();
        let outcome = {
            let mut state = self.lock_state();
            let Some(index) = state.councils.iter().position(|council| council.id == id) else {
                return Err("unknown council".into());
            };
            match mutate(&mut state.councils[index], now) {
                Ok(()) => {
                    let council = state.councils[index].clone();
                    upsert_council_card(&mut state, &council);
                    state.bump();
                    let conversation_id = state
                        .threads
                        .iter()
                        .find(|thread| thread.id == council.thread_id)
                        .map(|thread| thread.conversation_id.clone())
                        .unwrap_or_else(|| crate::everyone::EVERYONE_CONVERSATION.into());
                    Ok((council, state.clone(), conversation_id))
                }
                Err(error) => Err(error),
            }
        };
        let (council, snapshot, conversation_id) = outcome?;
        self.persist(&snapshot);
        self.events.publish(
            &conversation_id,
            &council.task_id,
            "council",
            json!({"council": council.document()}),
        );
        Ok(council)
    }

    /// Convene and start a bounded council. A missing task id creates the
    /// durable parent task, because the council itself is work the owner can
    /// inspect and cancel rather than an invisible host loop.
    pub(crate) fn convene_council(
        self: &Arc<Self>,
        thread_id: Option<&str>,
        task_id: Option<&str>,
        question: &str,
        members: Vec<String>,
        budget: CouncilBudget,
    ) -> Result<Council, String> {
        let question = council::clean_text(question, 2_000);
        if question.is_empty() {
            return Err("question is required".into());
        }
        let now = now_millis();
        let (council, snapshot, conversation_id) = {
            let mut state = self.lock_state();
            if !state.control.profile.allows_writes() {
                return Err("the read-only posture cannot run a council".into());
            }
            if thread_id.is_some_and(|id| {
                !state
                    .threads
                    .iter()
                    .any(|thread| thread.id == id && !thread.archived)
            }) {
                return Err("unknown thread".into());
            }
            let thread_id = match thread_id {
                Some(id) => id.to_owned(),
                None => task_id
                    .and_then(|id| state.task_threads.get(id).cloned())
                    .unwrap_or_else(|| {
                        state
                            .start_everyone_thread(&format!("Council: {}", question))
                            .id
                    }),
            };
            let members = if members.is_empty() {
                valid_members(&state, &default_members(&state))?
            } else {
                valid_members(&state, &members)?
            };
            for member in &members {
                let card = marble(&state, member);
                let card = card.as_ref().and_then(|marble| marble.card.as_ref());
                if !card.is_some_and(|card| {
                    card.tools.allows(crate::tools::COUNCIL_PROPOSE)
                        && card.tools.allows(crate::tools::COUNCIL_VOTE)
                }) {
                    return Err(format!(
                        "council member {member} does not hold the council proposal and vote tools"
                    ));
                }
            }
            let critic = designated_critic_in_members("lead", &members);
            let critic_agent = marble(&state, critic);
            let critic_card = critic_agent
                .as_ref()
                .and_then(|marble| marble.card.as_ref());
            if !critic_card.is_some_and(|card| card.tools.allows(crate::tools::COUNCIL_CRITIQUE)) {
                return Err(format!(
                    "council critic {critic} does not hold the council critique tool"
                ));
            }
            let chair_agent = marble(&state, "lead");
            let chair_card = chair_agent.as_ref().and_then(|marble| marble.card.as_ref());
            if !chair_card.is_some_and(|card| card.tools.allows(crate::tools::COUNCIL_DECIDE)) {
                return Err("council chair lead does not hold the council decision tool".into());
            }
            let task_id = match task_id.filter(|id| !id.trim().is_empty()) {
                Some(id) => {
                    if !state.tasks.iter().any(|task| task.id == id) {
                        return Err("unknown task".into());
                    }
                    id.trim().to_owned()
                }
                None => {
                    let id = format!("task-council-{}", crate::next_request_id());
                    let conversation_id = state
                        .threads
                        .iter()
                        .find(|thread| thread.id == thread_id)
                        .map(|thread| thread.conversation_id.clone())
                        .unwrap_or_else(|| crate::everyone::EVERYONE_CONVERSATION.into());
                    state.upsert_task(TaskRecord {
                        id: id.clone(),
                        conversation_id,
                        marble_id: "lead".into(),
                        status: "running".into(),
                        owner: "prism".into(),
                        prompt: question.clone(),
                        at: now,
                        routine_id: String::new(),
                    });
                    state.task_threads.insert(id.clone(), thread_id.clone());
                    id
                }
            };
            if !state.task_threads.contains_key(&task_id) {
                state
                    .task_threads
                    .insert(task_id.clone(), thread_id.clone());
            }
            let council = Council::new(
                &thread_id, &task_id, &question, "lead", members, budget, now,
            );
            state.councils.push(council.clone());
            upsert_council_card(&mut state, &council);
            state.bump();
            let conversation_id = state
                .threads
                .iter()
                .find(|thread| thread.id == thread_id)
                .map(|thread| thread.conversation_id.clone())
                .unwrap_or_else(|| crate::everyone::EVERYONE_CONVERSATION.into());
            (council, state.clone(), conversation_id)
        };
        self.persist(&snapshot);
        self.publish_task_event(&council.task_id, "task.updated");
        self.events.publish(
            &conversation_id,
            &council.task_id,
            "council",
            json!({"council": council.document()}),
        );
        self.spawn_council_runner(&council.id);
        Ok(council)
    }

    fn council_cancel_flag(&self, id: &str) -> Arc<AtomicBool> {
        self.council_cancels
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entry(id.to_owned())
            .or_insert_with(|| Arc::new(AtomicBool::new(false)))
            .clone()
    }

    fn spawn_council_runner(self: &Arc<Self>, id: &str) {
        let id = id.to_owned();
        let already = self
            .council_cancels
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains_key(&id);
        if already {
            return;
        }
        let cancel = self.council_cancel_flag(&id);
        let pool = Arc::clone(self);
        let runner_id = id.clone();
        if let Err(error) = std::thread::Builder::new()
            .name(format!("glass-marble-council-{id}"))
            .spawn(move || pool.run_council(runner_id, cancel))
        {
            tracing::error!(%error, "could not start council orchestration");
            let _ = self.cancel_council(&id);
        }
    }

    /// Restart recovery: active durable councils resume from their current
    /// phase. Artifacts already recorded are not rerun, and a missing artifact
    /// simply means that phase's next wave cannot complete it.
    pub fn resume_councils(self: &Arc<Self>) -> usize {
        let ids = self
            .lock_state()
            .councils
            .iter()
            .filter(|council| council.active())
            .map(|council| council.id.clone())
            .collect::<Vec<_>>();
        for id in &ids {
            self.spawn_council_runner(id);
        }
        ids.len()
    }

    /// Owner cancellation is explicit and durable. In-flight member turns see
    /// the same cancellation flag; no new wave starts after it is set.
    pub fn cancel_council(&self, id: &str) -> Result<Council, String> {
        let Some(existing) = self.council_snapshot(id) else {
            return Err("unknown council".into());
        };
        if !existing.active() {
            return Ok(existing);
        }
        self.council_cancel_flag(id).store(true, Ordering::Relaxed);
        let council = self.mutate_council(id, |council, now| {
            if council.active() {
                council.finish("cancelled", now);
            }
            Ok(())
        })?;
        self.finish_council_task(&council, "cancelled");
        Ok(council)
    }

    /// Owner overrule is itself the decision and closes the council inline.
    pub fn overrule_council(&self, id: &str, decision: &str) -> Result<Council, String> {
        self.council_cancel_flag(id).store(true, Ordering::Relaxed);
        let council =
            self.mutate_council(id, |council, now| council::overrule(council, decision, now))?;
        self.finish_council_task(&council, "completed");
        Ok(council)
    }

    fn finish_council_task(&self, council: &Council, status: &str) {
        if council.task_id.is_empty() {
            return;
        }
        let snapshot = {
            let mut state = self.lock_state();
            if state
                .tasks
                .iter()
                .any(|task| task.id == council.task_id && task.status == status)
            {
                return;
            }
            if !state.set_task_status(&council.task_id, status) {
                return;
            }
            state.bump();
            state.clone()
        };
        self.persist(&snapshot);
        self.publish_task_event(&council.task_id, "task.settled");
    }

    fn transition_council(&self, id: &str, phase: &str) -> Result<Council, String> {
        self.mutate_council(id, |council, now| {
            if council.active() {
                council.phase = phase.into();
                council.touch(now);
            }
            Ok(())
        })
    }

    fn note_council_usage(&self, id: &str, replies: &[Option<crate::MarbleReply>]) {
        let _ = self.mutate_council(id, |council, now| {
            // maxTurns bounds member engine turns, including a turn that fails
            // before producing a reply; token spend remains the precise cost
            // ceiling for the parallel member engines inside one wave.
            council.spent.turns = council
                .spent
                .turns
                .saturating_add(replies.len().min(u32::MAX as usize) as u32);
            for reply in replies.iter().flatten() {
                council.add_usage(reply.usage.as_ref());
            }
            council.touch(now);
            Ok(())
        });
    }

    fn run_council_wave(
        self: &Arc<Self>,
        council: &Council,
        turns: &[CouncilTurn],
        cancel: &Arc<AtomicBool>,
    ) -> Vec<Option<crate::MarbleReply>> {
        let mut results = Vec::new();
        let pseudo_thread = council_session_thread(&council.id);
        for chunk in turns.chunks(MARBLE_ENGINES) {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let chunk_results = std::thread::scope(|threads| {
                let mut handles = Vec::new();
                for turn in chunk {
                    let pseudo_thread = pseudo_thread.as_str();
                    handles.push(threads.spawn(move || {
                        if cancel.load(Ordering::Relaxed) {
                            return None;
                        }
                        let root = match self.workspace_root(&turn.agent) {
                            Ok(root) => root,
                            Err(error) => {
                                tracing::warn!(
                                    %error,
                                    marble = %turn.agent.id,
                                    council = %council.id,
                                    "council turn could not open its workspace"
                                );
                                return None;
                            }
                        };
                        let lane_thread = if turn.cheap {
                            cheap_council_session_thread(&council.id)
                        } else {
                            pseudo_thread.to_owned()
                        };
                        self.run_marble(
                            &turn.agent,
                            root,
                            &turn.instruction,
                            Some(lane_thread),
                            None,
                            None,
                            Some(GroupTurn {
                                context: &turn.context,
                                cancel,
                                everyone_entry: None,
                                round_reservation: None,
                                retry_task_id: None,
                                validate_membership: false,
                                cheap: turn.cheap,
                            }),
                            &[],
                            None,
                        )
                    }));
                }
                handles
                    .into_iter()
                    .map(|handle| handle.join().unwrap_or(None))
                    .collect::<Vec<_>>()
            });
            results.extend(chunk_results);
        }
        results
    }

    /// Run the phase machine. Every boundary is serialized after the whole
    /// parallel wave joins, because critique/revision/vote context depends on
    /// all earlier artifacts rather than whichever response happened to finish.
    fn run_council(self: Arc<Self>, id: String, cancel: Arc<AtomicBool>) {
        let Some(initial) = self.council_snapshot(&id) else {
            return;
        };
        let watchdog_done = Arc::new(AtomicBool::new(false));
        if let Some(deadline) = council_deadline_remaining(&initial, now_millis()) {
            let cancel = Arc::clone(&cancel);
            let done = Arc::clone(&watchdog_done);
            std::thread::spawn(move || {
                let started = Instant::now();
                while !done.load(Ordering::Relaxed) && started.elapsed() < deadline {
                    std::thread::sleep(DEADLINE_TICK);
                }
                if !done.load(Ordering::Relaxed) {
                    cancel.store(true, Ordering::Relaxed);
                }
            });
        } else {
            cancel.store(true, Ordering::Relaxed);
        }

        let phases = ["propose", "critique", "revise", "vote", "synthesize"];
        for phase in phases {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let Some(current) = self.council_snapshot(&id) else {
                break;
            };
            if !current.active() {
                break;
            }
            // Token and turn ceilings are hard caps: a council may not spend
            // past its budget merely to reach a more graceful ending.
            if current.token_budget_exceeded() || current.turn_budget_exceeded() {
                let _ = self.cancel_council(&id);
                break;
            }
            if current.phase != phase {
                // Recovery after restart resumes at the durable phase rather
                // than rewinding completed artifact phases.
                if phase_order(&current.phase) > phase_order(phase) {
                    continue;
                }
                if phase_order(&current.phase) < phase_order(phase) {
                    continue;
                }
            }
            let mut attempts = 0u8;
            let mut last_wave_complete = false;
            loop {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                while !cancel.load(Ordering::Relaxed) && self.lock_state().control.paused {
                    std::thread::sleep(DEADLINE_TICK);
                }
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let Some(before_wave) = self.council_snapshot(&id) else {
                    break;
                };
                if !before_wave.active() || before_wave.phase != phase {
                    break;
                }
                if before_wave.token_budget_exceeded() || before_wave.turn_budget_exceeded() {
                    break;
                }
                let turns = council_turns(&self.lock_state(), &before_wave, phase);
                if turns.is_empty() {
                    break;
                }
                attempts = attempts.saturating_add(1);
                let replies = self.run_council_wave(&before_wave, &turns, &cancel);
                self.note_council_usage(&id, &replies);
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let Some(after_wave) = self.council_snapshot(&id) else {
                    break;
                };
                let complete = council_phase_complete(&after_wave, phase, &turns, &replies);
                last_wave_complete = complete;
                if complete && phase == "synthesize" {
                    break;
                }
                if after_wave.token_budget_exceeded() || after_wave.turn_budget_exceeded() {
                    let _ = self.cancel_council(&id);
                    break;
                }
                if complete || attempts >= 2 {
                    break;
                }
            }
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let Some(after) = self.council_snapshot(&id) else {
                break;
            };
            if !after.active() {
                break;
            }
            if retry_allowance_exhausted_incomplete(attempts, last_wave_complete) {
                // A critique or revision with a real reply may legitimately
                // produce no artifact, but a turn that never answered is not a
                // pass. Once the retry allowance is exhausted, cancel instead
                // of advancing a partial strict artifact set.
                let _ = self.cancel_council(&id);
                break;
            }
            match phase {
                "propose" if after.proposals.is_empty() => {
                    let _ = self.cancel_council(&id);
                    break;
                }
                "synthesize" if after.decision.is_none() => {
                    // Do not invent a decision in the chair's name. The object
                    // is cancelled explicitly, with all artifacts still visible.
                    let _ = self.cancel_council(&id);
                    break;
                }
                _ => {
                    let next = match phase {
                        "propose" => "critique",
                        "critique" => "revise",
                        "revise" => "vote",
                        "vote" => "synthesize",
                        _ => "done",
                    };
                    if next == "done" {
                        break;
                    }
                    let _ = self.transition_council(&id, next);
                }
            }
        }
        watchdog_done.store(true, Ordering::Relaxed);
        self.council_cancels
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&id);
        if cancel.load(Ordering::Relaxed)
            && self
                .council_snapshot(&id)
                .is_some_and(|council| council.active())
        {
            let _ = self.mutate_council(&id, |council, now| {
                if council.active() {
                    council.finish("cancelled", now);
                }
                Ok(())
            });
        }
        if let Some(final_council) = self.council_snapshot(&id) {
            let status = if final_council.phase == "done" {
                "completed"
            } else {
                "cancelled"
            };
            self.finish_council_task(&final_council, status);
        }
    }

    /// Structured artifact tools. Scope validation prevents a Marble in an
    /// ordinary chat from mutating a council it merely knows the id of; the
    /// exact hidden council session is the only writer besides the owner API.
    fn council_tool_scope_valid(&self, scope: &crate::tools::ToolScope, council: &Council) -> bool {
        let scoped = crate::everyone::scoped_thread(&scope.conversation_id);
        scoped == Some(council_session_thread(&council.id).as_str())
            || scoped == Some(cheap_council_session_thread(&council.id).as_str())
    }

    fn council_artifact_tool(
        &self,
        marble: &PrismMarble,
        scope: &crate::tools::ToolScope,
        name: &str,
        arguments: &Value,
    ) -> ToolOutcome {
        let id = arguments["council"].as_str().unwrap_or_default();
        if id.is_empty() {
            return ToolOutcome::error("council is required");
        }
        let Some(existing) = self.council_snapshot(id) else {
            return ToolOutcome::error("unknown council");
        };
        if !self.council_tool_scope_valid(scope, &existing) {
            return ToolOutcome::error(
                "council artifacts may only be written from that council turn",
            );
        }
        let now = now_millis();
        let result = match name {
            crate::tools::COUNCIL_PROPOSE => self.mutate_council(id, |council, _| {
                council::record_proposal(
                    council,
                    &marble.id,
                    arguments["text"].as_str().unwrap_or_default(),
                    arguments.get("evidenceRefs"),
                    now,
                )
            }),
            crate::tools::COUNCIL_CRITIQUE => {
                let designated = designated_critic(&existing);
                if marble.id != designated {
                    return ToolOutcome::error(format!(
                        "{designated} is the designated critic for this council"
                    ));
                }
                self.mutate_council(id, |council, _| {
                    council::record_critique(
                        council,
                        &marble.id,
                        arguments["targetProposal"]
                            .as_u64()
                            .unwrap_or(usize::MAX as u64) as usize,
                        arguments["text"].as_str().unwrap_or_default(),
                        arguments["severity"].as_str().unwrap_or_default(),
                        now,
                    )
                })
            }
            crate::tools::COUNCIL_VOTE => self.mutate_council(id, |council, _| {
                council::record_vote(
                    council,
                    &marble.id,
                    arguments["option"].as_u64().unwrap_or(usize::MAX as u64) as usize,
                    arguments["confidence"].as_f64().unwrap_or(-1.0),
                    arguments["rationale"].as_str().unwrap_or_default(),
                    now,
                )
            }),
            crate::tools::COUNCIL_DECIDE => {
                let dissent = match council::parse_dissent(arguments.get("dissent")) {
                    Ok(dissent) => dissent,
                    Err(error) => return ToolOutcome::error(error),
                };
                self.mutate_council(id, |council, _| {
                    council::record_decision(
                        council,
                        &marble.id,
                        arguments["decision"].as_str().unwrap_or_default(),
                        dissent,
                        now,
                    )
                })
            }
            _ => return ToolOutcome::error(format!("{name} is not a council artifact tool")),
        };
        match result {
            Ok(council) => {
                ToolOutcome::ok(json!({"ok":true,"council":council.document()}).to_string())
            }
            Err(error) => ToolOutcome::error(error),
        }
    }

    pub(crate) fn council_tool(
        self: &Arc<Self>,
        marble: &PrismMarble,
        scope: &crate::tools::ToolScope,
        name: &str,
        arguments: &Value,
    ) -> ToolOutcome {
        if name == crate::tools::COUNCIL_CONVENE {
            if marble.id != "lead" {
                return ToolOutcome::error("only Lead may convene a council");
            }
            // Urgency skips councils outright: when the owner is in a hurry
            // the convene never starts, and the outcome tells the model to
            // answer directly instead of spending the round on process.
            if crate::affect::urgent_now(crate::worker::now_millis()) {
                return ToolOutcome::error(
                    "the owner is in a hurry right now; answer directly and skip the council",
                );
            }
            let question = arguments["question"].as_str().unwrap_or_default();
            let members = match parse_members(arguments.get("members")) {
                Ok(members) => members,
                Err(error) => return ToolOutcome::error(error),
            };
            let budget = match council::budget_from_value(arguments.get("budget")) {
                Ok(budget) => budget,
                Err(error) => return ToolOutcome::error(error),
            };
            let thread = {
                let state = self.lock_state();
                scoped_council_thread(&state, scope)
            };
            match self.convene_council(thread.as_deref(), None, question, members, budget) {
                Ok(council) => {
                    ToolOutcome::ok(json!({"ok":true,"council":council.document()}).to_string())
                }
                Err(error) => ToolOutcome::error(error),
            }
        } else {
            self.council_artifact_tool(marble, scope, name, arguments)
        }
    }
}

fn phase_order(phase: &str) -> usize {
    match phase {
        "propose" => 0,
        "critique" => 1,
        "revise" => 2,
        "vote" => 3,
        "synthesize" => 4,
        _ => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_council_sessions_are_scoped_to_the_exact_council() {
        let thread = council_session_thread("council-1");
        let session = crate::everyone::session_id("lead", Some(&thread));
        assert_eq!(
            crate::everyone::scoped_thread(&session),
            Some("council-thread-council-1")
        );
        assert_ne!(thread, "council-thread-council-2");
    }

    #[test]
    fn member_lists_dedupe_preserve_order_and_bound_size() {
        let mut state = ProductState::default();
        state.prism.install_template();
        let members = valid_members(
            &state,
            &[
                "researcher".into(),
                "lead".into(),
                "researcher".into(),
                "missing".into(),
            ],
        );
        assert!(members.is_err());
        let members = valid_members(&state, &["researcher".into(), "lead".into()]).unwrap();
        assert_eq!(members, ["researcher", "lead"]);
        assert!(valid_members(&state, &["researcher".into()]).is_err());
    }

    fn council_for_test(budget: CouncilBudget) -> Council {
        Council::new(
            "thread-1",
            "task-1",
            "choose safely",
            "lead",
            vec!["lead".into(), "researcher".into()],
            budget,
            1_000,
        )
    }

    fn test_turn(state: &ProductState, id: &str) -> CouncilTurn {
        CouncilTurn {
            agent: marble(state, id).unwrap(),
            context: String::new(),
            instruction: String::new(),
            cheap: false,
        }
    }

    fn test_reply(cancelled: bool) -> crate::MarbleReply {
        crate::MarbleReply {
            conversation_id: "conversation".into(),
            task_id: "task".into(),
            text: "reply".into(),
            reasoning: String::new(),
            usage: None,
            cancelled,
            group_action: None,
            knowledge_action: None,
        }
    }

    #[test]
    fn reply_aware_completion_requires_a_real_non_cancelled_reply() {
        let mut state = ProductState::default();
        state.prism.install_template();
        let council = council_for_test(CouncilBudget::default());
        let turns = vec![test_turn(&state, "lead")];
        assert!(!council_phase_complete(
            &council,
            "critique",
            &turns,
            &[None]
        ));
        assert!(!council_phase_complete(
            &council,
            "critique",
            &turns,
            &[Some(test_reply(true))]
        ));
        assert!(council_phase_complete(
            &council,
            "critique",
            &turns,
            &[Some(test_reply(false))]
        ));
    }

    #[test]
    fn strict_phases_require_every_member_artifact() {
        let mut state = ProductState::default();
        state.prism.install_template();
        let mut council = council_for_test(CouncilBudget::default());
        let turns = vec![test_turn(&state, "lead"), test_turn(&state, "researcher")];
        let replies = vec![Some(test_reply(false)), Some(test_reply(false))];
        assert!(!council_phase_complete(
            &council, "propose", &turns, &replies
        ));
        council.votes.push(crate::council::CouncilVote {
            marble: "lead".into(),
            option: 0,
            confidence: 0.8,
            rationale: "best fit".into(),
            created_at: 1,
        });
        assert!(!council_phase_complete(&council, "vote", &turns, &replies));
        council.votes.push(crate::council::CouncilVote {
            marble: "researcher".into(),
            option: 0,
            confidence: 0.7,
            rationale: "enough evidence".into(),
            created_at: 2,
        });
        assert!(council_phase_complete(&council, "vote", &turns, &replies));
    }

    #[test]
    fn retry_allowance_cancels_only_an_incomplete_last_wave() {
        assert!(!retry_allowance_exhausted_incomplete(1, false));
        assert!(retry_allowance_exhausted_incomplete(2, false));
        assert!(!retry_allowance_exhausted_incomplete(2, true));
    }

    #[test]
    fn durable_deadline_counts_from_creation_across_restart() {
        let council = council_for_test(CouncilBudget {
            deadline_ms: 1_000,
            ..CouncilBudget::default()
        });
        assert_eq!(
            council_deadline_remaining(&council, 1_500),
            Some(Duration::from_millis(500))
        );
        assert_eq!(council_deadline_remaining(&council, 2_000), None);
        assert_eq!(council_deadline_remaining(&council, 2_500), None);
    }
}
