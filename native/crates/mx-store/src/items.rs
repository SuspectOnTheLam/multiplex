//! Chat items (§2.4) as a pure function of session events (§2.7).
//!
//! [`items_from_events`] is the full recompute. [`ItemsBuilder`] is the same
//! fold kept in memory: [`ItemsBuilder::push`] applies one new event and
//! returns the delta clients need (`items` upserts, or `reset` after a
//! rollback). Applying every delta to a client-side list (replace by id,
//! append new ids) gives exactly the full recompute; the tests prove it.
//!
//! Mapping:
//! - `user_message` → `user` (id = `messageId`). A `user_message` is appended
//!   only when its message starts a turn (`sent`) or steers one (`steer`);
//!   one with `delivery: "queued"` is ignored. Messages waiting in the queue
//!   are not events: [`with_queue`] appends them after the derived items (see
//!   "Queued messages" below).
//! - `sdk` assistant messages → one `assistant` item per non-blank text block
//!   and one `thinking` item per non-blank thinking block (id =
//!   `<uuid>:<block index>`), and one `tool` item per `tool_use` block
//!   (id = the tool_use id, status `running`). `parent_tool_use_id` is carried.
//! - `tool_result` blocks (in later SDK user messages, or server-tool result
//!   blocks in assistant messages) update their tool item: `done`/`error`,
//!   `output` (text, at most 8000 characters; `outputTruncated` when cut) and
//!   `durationMs` (result event time − tool_use event time).
//! - A `thinking` item gets `durationMs` when the next SDK message of the same
//!   agent (same `parent_tool_use_id`) arrives, or when its turn ends: that
//!   event's time − the thinking block's event time.
//! - Compaction (M3): `system`/`status` with `status: "compacting"` opens a
//!   `compaction` item (`running`, id = that message's uuid);
//!   `system`/`compact_boundary` finishes it (`done`, trigger and
//!   `preTokens` from `compact_metadata`), or adds a finished one when none
//!   was open. The CLI's synthetic summary message that follows (a top-level
//!   SDK `user` text message) becomes the item's `summary`. `status` with
//!   `compact_result: "failed"` turns the open item into a warning `notice`.
//!   A compaction still running when its turn ends is closed there.
//! - `system` items (M3):
//!   - `apiRetry` from `system`/`api_retry`: one row per streak of retries
//!     ("Retrying (attempt n of m)…"), closed by the next top-level
//!     assistant or result message or the turn's end;
//!   - `modelChanged` when a top-level assistant message's `message.model`
//!     differs from the main agent's previous model;
//!   - `usageLimit` from a top-level assistant message with
//!     `error: "rate_limit"`;
//!   - `backgroundTask` from `system`/`task_started` (backgrounded tasks
//!     and `run_in_background` shells) and their `task_notification`;
//!   - `handOff` when a plan interaction is resolved `handOffPlan`, and
//!     before a `user_message` with origin `handOff`;
//!   - any event from a daemon-authored SDK message
//!     `{type: "system", subtype: "multiplex", event, text, data?, uuid}`
//!     ([`multiplex_system_message`]; how chat adds `forked`, `usageLimit`
//!     with a reset time, and other notices that need a typed row).
//! - Turn details (M3): the `turn` item's `startedAt` is its `turn_started`
//!   time; `model` is the main agent's last `message.model` in the turn;
//!   `usage` and `fastMode` come from the turn's top-level `result` message
//!   (`usage`, `fast_mode_state`). `files`/`filesTruncated` are copied from
//!   `turn_ended`.
//! - `interaction` → `interaction` (pending); `interaction_resolved` sets the
//!   resolution and status (`cancelled` when the daemon resolved it itself,
//!   see [`crate::interactions::status_for`]).
//! - `turn_started` + `turn_ended` → one `turn` item (id = turnId), placed at
//!   the turn's end. `index` is 1-based and counts the session's surviving
//!   turns. When a turn ends, its still-pending interactions become
//!   `cancelled`; when it ends in `error` or `interrupted`, tools still
//!   `running` become `error`.
//! - `notice` → `notice` (id = the event id).
//! - `rollback {toTurnId}` drops everything derived from that turn's start
//!   onward (if those events were not already marked reverted) and adds an
//!   info `notice`. A turn starts at its prompt: the `user_message` events
//!   directly before its `turn_started` (the daemon appends the prompt and
//!   then `turn_started`, with no event between them). A turn the CLI
//!   started on its own also takes the earlier `user_message` events named in
//!   its `turn_started.messageIds` (unconsumed steers, which sit inside the
//!   previous turn). This is the same set [`crate::WriteTx::revert_turn`]
//!   marks reverted.
//! - Events with `reverted_at` set are ignored.
//!
//! Queued messages: `session.items` is the derived items followed by one
//! `user` item (`delivery: "queued"`, id = the queue message id, ts =
//! `created_at`) per `queued`/`sending` row of `message_queue`, in queue
//! order ([`with_queue`]). When a queued message starts, the daemon appends
//! `user_message {messageId: <queue id>, delivery: "sent"}`, which upserts the
//! same id. Clients keep `queued` user items after all other items (they are
//! the pending tail), which [`apply_delta`] models. Use [`queue_delta`] for
//! what to send when the queue changes: an upsert on enqueue, `reset` on
//! cancel (there is no remove notification).
use std::collections::{HashMap, HashSet};

use mx_proto::chat::{Decision, MAX_TOOL_OUTPUT_CHARS, truncate_chars};
use mx_proto::local::SessionItemsResult;
use mx_proto::m3::chat::UserOrigin;
use mx_proto::m3::shared::TokenUsage;
use mx_proto::m3::transcript::{CompactionStatus, CompactionTrigger, SystemEvent};
use mx_proto::{
    ChatItem, EventBody, InteractionStatus, NoticeLevel, SessionEvent, ToolStatus, TurnOutcome,
    UserDelivery, summarize_tool,
};
use serde_json::{Value, json};

use crate::events::SessionEventRow;
use crate::interactions::status_for;
use crate::queue::{QueueState, QueuedMessage};

/// `session.items` page size when the client gives no `limit`.
pub const DEFAULT_ITEMS_LIMIT: u32 = 200;
/// The largest `limit` honoured by [`page_items`].
pub const MAX_ITEMS_LIMIT: u32 = 2000;

/// Derives the chat items of a session from its events (oldest first).
/// `worktree_root` makes tool-summary paths relative.
pub fn items_from_events(events: &[SessionEventRow], worktree_root: &str) -> Vec<ChatItem> {
    ItemsBuilder::from_events(events, worktree_root).into_items()
}

/// What one new event changed, for clients.
#[derive(Debug, Clone, PartialEq)]
pub enum ItemsDelta {
    /// Items created or changed, in order (possibly empty). Clients replace
    /// items with a known id in place and append the others.
    Upsert(Vec<ChatItem>),
    /// The list changed in a way upserts cannot express (rollback): re-fetch.
    Reset,
}

impl ItemsDelta {
    pub fn is_empty(&self) -> bool {
        matches!(self, ItemsDelta::Upsert(v) if v.is_empty())
    }

    /// The `session:<id>` notification body, or `None` when nothing changed.
    pub fn to_event_body(&self) -> Option<EventBody> {
        match self {
            ItemsDelta::Upsert(items) if items.is_empty() => None,
            ItemsDelta::Upsert(items) => Some(EventBody::Items {
                items: items.clone(),
            }),
            ItemsDelta::Reset => Some(EventBody::Reset),
        }
    }
}

/// Applies a delta to a client-side item list (what a client does with
/// `items`/`reset` notifications). `refetch` supplies the full list on reset.
/// Items with a known id are replaced in place, new ones appended, and then
/// `queued` user items are moved (stably) after all other items.
pub fn apply_delta(
    list: &mut Vec<ChatItem>,
    delta: &ItemsDelta,
    refetch: impl FnOnce() -> Vec<ChatItem>,
) {
    match delta {
        ItemsDelta::Reset => *list = refetch(),
        ItemsDelta::Upsert(items) => {
            for item in items {
                match list.iter_mut().find(|i| i.id() == item.id()) {
                    Some(slot) => *slot = item.clone(),
                    None => list.push(item.clone()),
                }
            }
            list.sort_by_key(is_queued_item);
        }
    }
}

/// True for a `user` item with `delivery: "queued"` (a message waiting in
/// the queue; always after every other item).
pub fn is_queued_item(item: &ChatItem) -> bool {
    matches!(
        item,
        ChatItem::User {
            delivery: UserDelivery::Queued,
            ..
        }
    )
}

/// The `user` item of a message waiting in the queue.
pub fn queued_item(msg: &QueuedMessage) -> ChatItem {
    ChatItem::User {
        id: msg.id.clone(),
        ts: msg.created_at,
        text: msg.text.clone(),
        delivery: UserDelivery::Queued,
        attachments: (!msg.attachments.is_empty()).then(|| msg.attachments.clone()),
        origin: None,
    }
}

/// `session.items`: the event-derived `items` followed by a `queued` user
/// item for every `queued` or `sending` message of `queue` (in the given
/// order, normally queue position) whose id is not already an item (a
/// message whose `user_message` was appended is shown from the event).
pub fn with_queue(mut items: Vec<ChatItem>, queue: &[QueuedMessage]) -> Vec<ChatItem> {
    let waiting: Vec<&QueuedMessage> = queue
        .iter()
        .filter(|m| matches!(m.state, QueueState::Queued | QueueState::Sending))
        .collect();
    if waiting.is_empty() {
        return items;
    }
    let known: HashSet<String> = items.iter().map(|i| i.id().to_owned()).collect();
    items.extend(
        waiting
            .into_iter()
            .filter(|m| !known.contains(&m.id))
            .map(queued_item),
    );
    items
}

/// What to send `session:<id>` subscribers after a queue message changed to
/// `msg.state`:
/// - `queued` (enqueued, or back in line after a failed send): upsert its
///   queued item;
/// - `cancelled`: `reset`, because the item disappears;
/// - `sending` / `sent`: nothing; the `user_message` the daemon appends when
///   the message starts upserts the same id with `delivery: "sent"`.
pub fn queue_delta(msg: &QueuedMessage) -> ItemsDelta {
    match msg.state {
        QueueState::Queued => ItemsDelta::Upsert(vec![queued_item(msg)]),
        QueueState::Cancelled => ItemsDelta::Reset,
        QueueState::Sending | QueueState::Sent => ItemsDelta::Upsert(Vec::new()),
    }
}

/// One page of items for `session.items`: the `limit` items before position
/// `before_index` (default: the end), oldest first. `hasMore` says whether
/// older items exist.
pub fn page_items(
    items: &[ChatItem],
    before_index: Option<u64>,
    limit: Option<u32>,
) -> SessionItemsResult {
    let end = before_index
        .map(|b| (b.min(items.len() as u64)) as usize)
        .unwrap_or(items.len());
    let limit = limit
        .unwrap_or(DEFAULT_ITEMS_LIMIT)
        .clamp(1, MAX_ITEMS_LIMIT) as usize;
    let start = end.saturating_sub(limit);
    SessionItemsResult {
        items: items[start..end].to_vec(),
        has_more: start > 0,
    }
}

#[derive(Debug, Clone)]
struct OpenTurn {
    index: u32,
    start_checkpoint: String,
    /// The `turn_started` time.
    started_at: Option<i64>,
}

/// What the SDK messages of the open turn said about it (M3 turn details).
#[derive(Debug, Clone, Default, PartialEq)]
struct TurnDetails {
    model: Option<String>,
    usage: Option<TokenUsage>,
    fast_mode: Option<bool>,
}

/// A streak of API retries shown as one `apiRetry` row.
#[derive(Debug, Clone)]
struct OpenRetry {
    id: String,
    ts: i64,
    attempt: u64,
    data: Value,
}

/// SDK `system` subtypes the daemon stores as `sdk` events (the rest, such
/// as `init`, are not needed for items): see [`stores_system_message`].
const STORED_SYSTEM_SUBTYPES: &[&str] = &[
    "compact_boundary",
    "api_retry",
    "task_started",
    "task_notification",
    MULTIPLEX_SUBTYPE,
];

/// The `subtype` of daemon-authored system messages
/// ([`multiplex_system_message`]).
pub const MULTIPLEX_SUBTYPE: &str = "multiplex";

/// Whether the daemon should store an SDK `system` message: the subtypes
/// items are derived from, and `status` messages about compaction
/// (`status: "compacting"`, or a `compact_result`). Other system messages
/// (`init`, `requesting` status, hooks…) are not stored.
pub fn stores_system_message(msg: &Value) -> bool {
    if msg.get("type").and_then(Value::as_str) != Some("system") {
        return false;
    }
    match msg.get("subtype").and_then(Value::as_str) {
        Some("status") => {
            msg.get("status").and_then(Value::as_str) == Some("compacting")
                || msg.get("compact_result").is_some_and(|r| !r.is_null())
        }
        Some(s) => STORED_SYSTEM_SUBTYPES.contains(&s),
        None => false,
    }
}

/// A daemon-authored SDK message that becomes one `system` item (id =
/// `uuid`) when stored as an `sdk` event: how the daemon adds typed rows
/// such as `forked` or a `usageLimit` with its reset time.
pub fn multiplex_system_message(
    uuid: &str,
    event: SystemEvent,
    text: &str,
    data: Option<Value>,
) -> Value {
    let mut m = json!({
        "type": "system",
        "subtype": MULTIPLEX_SUBTYPE,
        "uuid": uuid,
        "event": event,
        "text": text,
    });
    if let Some(data) = data {
        m["data"] = data;
    }
    m
}

/// A readable model name for system rows: "claude-opus-4-5-20251101" →
/// "Opus 4.5", "claude-3-5-sonnet-20241022" → "Sonnet 3.5". Ids that don't
/// look like Claude model ids are returned as they are.
pub fn model_display_name(model: &str) -> String {
    let base = model.split('[').next().unwrap_or(model);
    let Some(rest) = base.strip_prefix("claude-") else {
        return model.to_owned();
    };
    let mut family: Option<&str> = None;
    let mut numbers: Vec<&str> = Vec::new();
    for part in rest.split('-') {
        if part.chars().all(|c| c.is_ascii_digit()) {
            // A date suffix (20251101) is not part of the version.
            if part.len() <= 2 {
                numbers.push(part);
            }
        } else if family.is_none() && part.chars().all(|c| c.is_ascii_alphabetic()) {
            family = Some(part);
        } else {
            return model.to_owned();
        }
    }
    let Some(family) = family else {
        return model.to_owned();
    };
    let mut name = String::new();
    let mut chars = family.chars();
    if let Some(first) = chars.next() {
        name.extend(first.to_uppercase());
        name.push_str(chars.as_str());
    }
    if !numbers.is_empty() {
        name.push(' ');
        name.push_str(&numbers.join("."));
    }
    name
}

/// The incremental form of [`items_from_events`].
#[derive(Debug, Clone)]
pub struct ItemsBuilder {
    root: String,
    items: Vec<ChatItem>,
    pos: HashMap<String, usize>,
    turn_count: u32,
    open_turns: HashMap<String, OpenTurn>,
    /// Interaction ids still pending, oldest first.
    pending_interactions: Vec<String>,
    /// Tool ids still running, oldest first.
    running_tools: Vec<String>,
    /// Thinking items without a duration yet: (item id, the SDK message uuid
    /// it came from, its agent's parent_tool_use_id).
    open_thinking: Vec<(String, String, Option<String>)>,
    /// Every non-reverted event applied so far (rollback recomputes from it).
    applied: Vec<SessionEventRow>,
    /// M3: details of the open turn, from its SDK messages.
    turn_details: TurnDetails,
    /// M3: the main agent's model as last seen ("Model changed to …").
    last_model: Option<String>,
    /// M3: the `compaction` item still running.
    open_compaction: Option<String>,
    /// M3: a finished compaction whose summary message may follow.
    awaiting_summary: Option<String>,
    /// M3: the `apiRetry` row of the current streak of retries.
    open_retry: Option<OpenRetry>,
    /// M3: background tasks shown as rows: task id → description.
    background_tasks: HashMap<String, String>,
    /// M3: the text of the latest user message (a `/compact` prompt makes a
    /// running compaction manual).
    last_prompt: Option<String>,
}

impl ItemsBuilder {
    pub fn new(worktree_root: &str) -> Self {
        ItemsBuilder {
            root: worktree_root.to_owned(),
            items: Vec::new(),
            pos: HashMap::new(),
            turn_count: 0,
            open_turns: HashMap::new(),
            pending_interactions: Vec::new(),
            running_tools: Vec::new(),
            open_thinking: Vec::new(),
            applied: Vec::new(),
            turn_details: TurnDetails::default(),
            last_model: None,
            open_compaction: None,
            awaiting_summary: None,
            open_retry: None,
            background_tasks: HashMap::new(),
            last_prompt: None,
        }
    }

    pub fn from_events(events: &[SessionEventRow], worktree_root: &str) -> Self {
        let mut b = Self::new(worktree_root);
        for e in events {
            b.push(e);
        }
        b
    }

    /// The current items, oldest first.
    pub fn items(&self) -> &[ChatItem] {
        &self.items
    }

    pub fn into_items(self) -> Vec<ChatItem> {
        self.items
    }

    pub fn item(&self, id: &str) -> Option<&ChatItem> {
        self.pos.get(id).map(|&i| &self.items[i])
    }

    /// Turns counted so far (the index the last turn got).
    pub fn turn_count(&self) -> u32 {
        self.turn_count
    }

    /// The worktree root used for tool summaries.
    pub fn root(&self) -> &str {
        &self.root
    }

    /// Applies one event (in `idx` order) and returns what changed.
    pub fn push(&mut self, row: &SessionEventRow) -> ItemsDelta {
        if row.reverted_at.is_some() {
            return ItemsDelta::Upsert(Vec::new());
        }
        if let SessionEvent::Rollback {
            to_turn_id,
            restored_files,
        } = &row.event
        {
            let at = self.applied.iter().rposition(|r| {
                matches!(&r.event, SessionEvent::TurnStarted { turn_id, .. } if turn_id == to_turn_id)
            });
            let reset = if let Some(at) = at {
                // The turn starts at its prompt (the user_message events
                // directly before turn_started), as in `revert_turn`.
                let mut p = at;
                while p > 0 && matches!(self.applied[p - 1].event, SessionEvent::UserMessage { .. })
                {
                    p -= 1;
                }
                // A turn the CLI started on its own also takes the earlier
                // messages it ran (unconsumed steers) with it.
                let prompts: &[String] = match &self.applied[at].event {
                    SessionEvent::TurnStarted { message_ids, .. } => message_ids,
                    _ => &[],
                };
                let kept: Vec<SessionEventRow> = self.applied[..p]
                    .iter()
                    .filter(|r| {
                        !matches!(&r.event, SessionEvent::UserMessage { message_id, .. }
                            if prompts.contains(message_id))
                    })
                    .cloned()
                    .collect();
                let root = std::mem::take(&mut self.root);
                *self = Self::from_events(&kept, &root);
                true
            } else {
                false
            };
            let notice = self.rollback_notice(row, *restored_files);
            let mut touched = Vec::new();
            self.upsert(notice, &mut touched);
            self.applied.push(row.clone());
            return if reset {
                ItemsDelta::Reset
            } else {
                ItemsDelta::Upsert(self.collect(&touched))
            };
        }
        let mut touched = Vec::new();
        self.apply(row, &mut touched);
        self.applied.push(row.clone());
        ItemsDelta::Upsert(self.collect(&touched))
    }

    fn collect(&self, touched: &[String]) -> Vec<ChatItem> {
        touched
            .iter()
            .filter_map(|id| self.item(id).cloned())
            .collect()
    }

    fn upsert(&mut self, item: ChatItem, touched: &mut Vec<String>) {
        let id = item.id().to_owned();
        match self.pos.get(&id) {
            Some(&i) => self.items[i] = item,
            None => {
                self.pos.insert(id.clone(), self.items.len());
                self.items.push(item);
            }
        }
        if !touched.contains(&id) {
            touched.push(id);
        }
    }

    fn rollback_notice(&self, row: &SessionEventRow, restored_files: bool) -> ChatItem {
        ChatItem::Notice {
            id: row.event_id.clone(),
            ts: row.ts,
            level: NoticeLevel::Info,
            title: format!("Rolled back to before turn {}", self.turn_count + 1),
            text: Some(
                if restored_files {
                    "Files were restored to how they were before that turn."
                } else {
                    "Files were left as they are."
                }
                .to_owned(),
            ),
        }
    }

    fn apply(&mut self, row: &SessionEventRow, touched: &mut Vec<String>) {
        let ts = row.ts;
        match &row.event {
            // Queued messages come from message_queue, not events.
            SessionEvent::UserMessage {
                delivery: UserDelivery::Queued,
                ..
            } => {}
            SessionEvent::UserMessage {
                message_id,
                text,
                delivery,
                attachments,
                origin,
            } => {
                if *origin == Some(UserOrigin::HandOff) {
                    self.upsert(
                        ChatItem::System {
                            id: format!("handoff:{message_id}"),
                            ts,
                            event: SystemEvent::HandOff,
                            text: "Started from a plan handed off by another chat".to_owned(),
                            data: None,
                        },
                        touched,
                    );
                }
                self.last_prompt = Some(text.clone());
                self.upsert(
                    ChatItem::User {
                        id: message_id.clone(),
                        ts,
                        text: text.clone(),
                        delivery: *delivery,
                        attachments: (!attachments.is_empty()).then(|| attachments.clone()),
                        origin: *origin,
                    },
                    touched,
                )
            }
            SessionEvent::Sdk { message } => self.apply_sdk(row, message, touched),
            SessionEvent::TurnStarted {
                turn_id,
                start_checkpoint,
                ..
            } => {
                self.turn_count += 1;
                self.turn_details = TurnDetails::default();
                self.open_turns.insert(
                    turn_id.clone(),
                    OpenTurn {
                        index: self.turn_count,
                        start_checkpoint: start_checkpoint.clone(),
                        started_at: Some(ts),
                    },
                );
            }
            SessionEvent::TurnEnded {
                turn_id,
                outcome,
                end_checkpoint,
                stats,
                duration_ms,
                cost_usd,
                error,
                files,
                files_truncated,
            } => {
                let mut details = std::mem::take(&mut self.turn_details);
                let open = match self.open_turns.remove(turn_id) {
                    Some(o) => o,
                    None => match self.item(turn_id) {
                        // A repeated turn_ended: keep the turn's place, index
                        // and details.
                        Some(ChatItem::Turn {
                            index,
                            start_checkpoint,
                            started_at,
                            model,
                            usage,
                            fast_mode,
                            ..
                        }) => {
                            if details == TurnDetails::default() {
                                details = TurnDetails {
                                    model: model.clone(),
                                    usage: *usage,
                                    fast_mode: *fast_mode,
                                };
                            }
                            OpenTurn {
                                index: *index,
                                start_checkpoint: start_checkpoint.clone(),
                                started_at: *started_at,
                            }
                        }
                        _ => {
                            self.turn_count += 1;
                            OpenTurn {
                                index: self.turn_count,
                                start_checkpoint: String::new(),
                                started_at: None,
                            }
                        }
                    },
                };
                self.close_retry(*outcome == TurnOutcome::Error, touched);
                if let Some(id) = self.open_compaction.take() {
                    self.finish_compaction(&id, None, None, touched);
                }
                self.awaiting_summary = None;
                for id in std::mem::take(&mut self.pending_interactions) {
                    if let Some(ChatItem::Interaction {
                        id,
                        ts,
                        interaction,
                        resolution,
                        ..
                    }) = self.item(&id).cloned()
                    {
                        self.upsert(
                            ChatItem::Interaction {
                                id,
                                ts,
                                interaction,
                                status: InteractionStatus::Cancelled,
                                resolution,
                            },
                            touched,
                        );
                    }
                }
                self.close_thinking(ts, |_| true, touched);
                if *outcome != TurnOutcome::Success {
                    for id in std::mem::take(&mut self.running_tools) {
                        if let Some(ChatItem::Tool {
                            id,
                            ts: started,
                            name,
                            summary,
                            input,
                            output,
                            parent_tool_use_id,
                            output_truncated,
                            ..
                        }) = self.item(&id).cloned()
                        {
                            self.upsert(
                                ChatItem::Tool {
                                    id,
                                    ts: started,
                                    name,
                                    summary,
                                    input,
                                    status: ToolStatus::Error,
                                    output,
                                    parent_tool_use_id,
                                    duration_ms: Some(elapsed(started, ts)),
                                    output_truncated,
                                },
                                touched,
                            );
                        }
                    }
                }
                self.upsert(
                    ChatItem::Turn {
                        id: turn_id.clone(),
                        ts,
                        index: open.index,
                        outcome: *outcome,
                        start_checkpoint: open.start_checkpoint,
                        end_checkpoint: end_checkpoint.clone(),
                        stats: *stats,
                        duration_ms: *duration_ms,
                        cost_usd: *cost_usd,
                        error: error.clone(),
                        reverted_at: None,
                        files: files.clone(),
                        files_truncated: *files_truncated,
                        model: details.model,
                        usage: details.usage,
                        started_at: open.started_at,
                        fast_mode: details.fast_mode,
                    },
                    touched,
                );
            }
            SessionEvent::Interaction {
                interaction_id,
                interaction,
            } => {
                let (status, resolution) = match self.item(interaction_id) {
                    Some(ChatItem::Interaction {
                        status, resolution, ..
                    }) => (*status, resolution.clone()),
                    _ => {
                        self.pending_interactions.push(interaction_id.clone());
                        (InteractionStatus::Pending, None)
                    }
                };
                self.upsert(
                    ChatItem::Interaction {
                        id: interaction_id.clone(),
                        ts,
                        interaction: interaction.clone(),
                        status,
                        resolution,
                    },
                    touched,
                );
            }
            SessionEvent::InteractionResolved {
                interaction_id,
                resolution,
            } => {
                if let Some(ChatItem::Interaction {
                    id,
                    ts,
                    interaction,
                    ..
                }) = self.item(interaction_id).cloned()
                {
                    self.pending_interactions.retain(|p| p != interaction_id);
                    self.upsert(
                        ChatItem::Interaction {
                            id,
                            ts,
                            interaction,
                            status: status_for(resolution),
                            resolution: Some(resolution.clone()),
                        },
                        touched,
                    );
                    if resolution.decision == Decision::HandOffPlan {
                        self.upsert(
                            ChatItem::System {
                                id: format!("handoff:{interaction_id}"),
                                ts: row.ts,
                                event: SystemEvent::HandOff,
                                text: "Plan handed off to a new chat".to_owned(),
                                data: Some(json!({"interactionId": interaction_id})),
                            },
                            touched,
                        );
                    }
                }
            }
            SessionEvent::Notice { level, title, text } => self.upsert(
                ChatItem::Notice {
                    id: row.event_id.clone(),
                    ts,
                    level: *level,
                    title: title.clone(),
                    text: text.clone(),
                },
                touched,
            ),
            // Handled in `push`.
            SessionEvent::Rollback { .. } => {}
        }
    }

    fn apply_sdk(&mut self, row: &SessionEventRow, message: &Value, touched: &mut Vec<String>) {
        let ts = row.ts;
        let uuid = message
            .get("uuid")
            .and_then(Value::as_str)
            .unwrap_or(&row.event_id)
            .to_owned();
        let parent = message
            .get("parent_tool_use_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        // The next SDK message of the same agent ends its open thinking.
        if matches!(
            message.get("type").and_then(Value::as_str),
            Some("assistant" | "user" | "result")
        ) {
            let p = parent.clone();
            let u = uuid.clone();
            self.close_thinking(ts, |(_, from, agent)| *agent == p && *from != u, touched);
        }
        let ty = message.get("type").and_then(Value::as_str);
        let top_level = parent.is_none();
        if top_level && matches!(ty, Some("assistant" | "result")) {
            // A response arrived: the retries worked.
            self.close_retry(false, touched);
            if ty == Some("assistant") {
                self.awaiting_summary = None;
            }
        }
        if top_level && ty == Some("assistant") {
            self.note_main_assistant(message, &uuid, ts, touched);
        }
        if top_level && ty == Some("result") {
            self.note_result(message);
        }
        match ty {
            Some("assistant") => {
                let content = message.get("message").and_then(|m| m.get("content"));
                let blocks: Vec<Value> = match content {
                    Some(Value::Array(blocks)) => blocks.clone(),
                    Some(Value::String(s)) => vec![serde_json::json!({"type": "text", "text": s})],
                    _ => Vec::new(),
                };
                for (i, block) in blocks.iter().enumerate() {
                    let block_type = block.get("type").and_then(Value::as_str).unwrap_or("");
                    match block_type {
                        "text" => {
                            let text = block.get("text").and_then(Value::as_str).unwrap_or("");
                            if !text.trim().is_empty() {
                                self.upsert(
                                    ChatItem::Assistant {
                                        id: format!("{uuid}:{i}"),
                                        ts,
                                        text: text.to_owned(),
                                        parent_tool_use_id: parent.clone(),
                                    },
                                    touched,
                                );
                            }
                        }
                        "thinking" => {
                            let text = block.get("thinking").and_then(Value::as_str).unwrap_or("");
                            if !text.trim().is_empty() {
                                let id = format!("{uuid}:{i}");
                                let duration_ms = match self.item(&id) {
                                    // Re-delivered: keep what it had.
                                    Some(ChatItem::Thinking { duration_ms, .. }) => *duration_ms,
                                    _ => {
                                        self.open_thinking.push((
                                            id.clone(),
                                            uuid.clone(),
                                            parent.clone(),
                                        ));
                                        None
                                    }
                                };
                                self.upsert(
                                    ChatItem::Thinking {
                                        id,
                                        ts,
                                        text: text.to_owned(),
                                        duration_ms,
                                    },
                                    touched,
                                );
                            }
                        }
                        "tool_use" | "server_tool_use" | "mcp_tool_use" => {
                            self.apply_tool_use(block, ts, parent.clone(), touched);
                        }
                        _ if is_result_block(block) => self.apply_tool_result(block, ts, touched),
                        _ => {}
                    }
                }
            }
            Some("user") => {
                let content = message.get("message").and_then(|m| m.get("content"));
                if let Some(Value::Array(blocks)) = content {
                    for block in blocks {
                        if is_result_block(block) {
                            self.apply_tool_result(block, ts, touched);
                        }
                    }
                }
                if top_level && let Some(id) = self.awaiting_summary.clone() {
                    if let Some(summary) = compaction_summary(message) {
                        self.awaiting_summary = None;
                        self.set_compaction_summary(&id, summary, touched);
                    } else if content.is_some_and(has_result_block) {
                        // The conversation went on without a summary.
                        self.awaiting_summary = None;
                    }
                }
            }
            Some("system") => self.apply_system(message, uuid, ts, touched),
            _ => {}
        }
    }

    /// A top-level assistant message: the turn's model, a model change, a
    /// usage-limit error.
    fn note_main_assistant(
        &mut self,
        message: &Value,
        uuid: &str,
        ts: i64,
        touched: &mut Vec<String>,
    ) {
        if let Some(model) = message
            .get("message")
            .and_then(|m| m.get("model"))
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty() && !m.starts_with('<'))
        {
            if let Some(prev) = self.last_model.as_deref()
                && prev != model
            {
                let item = ChatItem::System {
                    id: format!("model:{uuid}"),
                    ts,
                    event: SystemEvent::ModelChanged,
                    text: format!("Model changed to {}", model_display_name(model)),
                    data: Some(json!({"from": prev, "to": model})),
                };
                self.upsert(item, touched);
            }
            self.last_model = Some(model.to_owned());
            self.turn_details.model = Some(model.to_owned());
        }
        if message.get("error").and_then(Value::as_str) == Some("rate_limit") {
            self.upsert(
                ChatItem::System {
                    id: format!("limit:{uuid}"),
                    ts,
                    event: SystemEvent::UsageLimit,
                    text: "Usage limit reached".to_owned(),
                    data: None,
                },
                touched,
            );
        }
    }

    /// A top-level `result` message: the turn's usage and fast mode (and
    /// its model when no assistant message named one).
    fn note_result(&mut self, message: &Value) {
        if let Some(u) = message.get("usage").filter(|u| u.is_object()) {
            let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
            self.turn_details.usage = Some(TokenUsage {
                input: n("input_tokens"),
                output: n("output_tokens"),
                cache_read: n("cache_read_input_tokens"),
                cache_write: n("cache_creation_input_tokens"),
            });
        }
        match message.get("fast_mode_state").and_then(Value::as_str) {
            Some("on") => self.turn_details.fast_mode = Some(true),
            Some(_) => self.turn_details.fast_mode = Some(false),
            None => {}
        }
        if self.turn_details.model.is_none()
            && let Some(Value::Object(models)) = message.get("modelUsage")
        {
            // The model that wrote the most (the main loop, normally).
            let main = models
                .iter()
                .max_by_key(|(_, u)| u.get("outputTokens").and_then(Value::as_u64).unwrap_or(0))
                .map(|(name, _)| name.clone());
            self.turn_details.model = main;
        }
    }

    /// SDK `system` messages: compaction, API retries, background tasks and
    /// daemon-authored rows.
    fn apply_system(&mut self, message: &Value, uuid: String, ts: i64, touched: &mut Vec<String>) {
        let subtype = message.get("subtype").and_then(Value::as_str).unwrap_or("");
        match subtype {
            "status" => {
                if message.get("status").and_then(Value::as_str) == Some("compacting") {
                    if self.open_compaction.is_none() {
                        let manual = self
                            .last_prompt
                            .as_deref()
                            .is_some_and(|p| p.trim_start().starts_with("/compact"));
                        self.open_compaction = Some(uuid.clone());
                        self.upsert(
                            ChatItem::Compaction {
                                id: uuid,
                                ts,
                                trigger: if manual {
                                    CompactionTrigger::Manual
                                } else {
                                    CompactionTrigger::Auto
                                },
                                status: CompactionStatus::Running,
                                pre_tokens: None,
                                summary: None,
                            },
                            touched,
                        );
                    }
                } else if message.get("compact_result").and_then(Value::as_str) == Some("failed")
                    && let Some(id) = self.open_compaction.take()
                {
                    let ts = self.item(&id).map(ChatItem::ts).unwrap_or(ts);
                    let text = message
                        .get("compact_error")
                        .and_then(Value::as_str)
                        .filter(|e| !e.trim().is_empty())
                        .map(str::to_owned);
                    self.upsert(
                        ChatItem::Notice {
                            id,
                            ts,
                            level: NoticeLevel::Warning,
                            title: "Couldn’t compact the chat history".to_owned(),
                            text,
                        },
                        touched,
                    );
                }
            }
            "compact_boundary" => {
                let meta = message.get("compact_metadata");
                let trigger = match meta.and_then(|m| m.get("trigger")).and_then(Value::as_str) {
                    Some("manual") => Some(CompactionTrigger::Manual),
                    Some("auto") => Some(CompactionTrigger::Auto),
                    _ => None,
                };
                let pre_tokens = meta
                    .and_then(|m| m.get("pre_tokens"))
                    .and_then(Value::as_u64);
                let id = match self.open_compaction.take() {
                    Some(id) => id,
                    None => {
                        self.upsert(
                            ChatItem::Compaction {
                                id: uuid.clone(),
                                ts,
                                trigger: trigger.unwrap_or(CompactionTrigger::Auto),
                                status: CompactionStatus::Done,
                                pre_tokens,
                                summary: None,
                            },
                            touched,
                        );
                        uuid
                    }
                };
                self.finish_compaction(&id, trigger, pre_tokens, touched);
                self.awaiting_summary = Some(id);
            }
            "api_retry" => {
                let attempt = message.get("attempt").and_then(Value::as_u64).unwrap_or(1);
                let max = message.get("max_retries").and_then(Value::as_u64);
                let mut data = json!({
                    "attempt": attempt,
                    "delayMs": message.get("retry_delay_ms").and_then(Value::as_u64).unwrap_or(0),
                });
                if let Some(max) = max {
                    data["maxRetries"] = json!(max);
                }
                if let Some(e) = message.get("error").and_then(Value::as_str) {
                    data["error"] = json!(e);
                }
                if let Some(s) = message.get("error_status").and_then(Value::as_u64) {
                    data["errorStatus"] = json!(s);
                }
                let (id, started) = match &self.open_retry {
                    Some(r) => (r.id.clone(), r.ts),
                    None => (uuid, ts),
                };
                let text = match max {
                    Some(max) if max > 0 => format!("Retrying (attempt {attempt} of {max})…"),
                    _ => format!("Retrying (attempt {attempt})…"),
                };
                self.open_retry = Some(OpenRetry {
                    id: id.clone(),
                    ts: started,
                    attempt,
                    data: data.clone(),
                });
                self.upsert(
                    ChatItem::System {
                        id,
                        ts: started,
                        event: SystemEvent::ApiRetry,
                        text,
                        data: Some(data),
                    },
                    touched,
                );
            }
            "task_started" => {
                let Some(task_id) = message.get("task_id").and_then(Value::as_str) else {
                    return;
                };
                let backgrounded = message.get("is_backgrounded").and_then(Value::as_bool)
                    == Some(true)
                    || message
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .and_then(|t| self.item(t))
                        .is_some_and(|i| {
                            matches!(i, ChatItem::Tool { input, .. }
                                if input.get("run_in_background").and_then(Value::as_bool) == Some(true))
                        });
                if !backgrounded {
                    return;
                }
                let description = message
                    .get("description")
                    .and_then(Value::as_str)
                    .filter(|d| !d.trim().is_empty())
                    .unwrap_or("Background task")
                    .to_owned();
                self.background_tasks
                    .insert(task_id.to_owned(), description.clone());
                self.upsert(
                    ChatItem::System {
                        id: format!("task:{task_id}"),
                        ts,
                        event: SystemEvent::BackgroundTask,
                        text: format!("Started in the background: {description}"),
                        data: Some(json!({"taskId": task_id, "state": "running"})),
                    },
                    touched,
                );
            }
            "task_notification" => {
                let Some(task_id) = message.get("task_id").and_then(Value::as_str) else {
                    return;
                };
                let Some(description) = self.background_tasks.get(task_id).cloned() else {
                    return;
                };
                let state = message
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("completed");
                let verb = match state {
                    "failed" => "Background task failed",
                    "stopped" => "Background task stopped",
                    _ => "Background task finished",
                };
                self.upsert(
                    ChatItem::System {
                        id: format!("task:{task_id}:{state}"),
                        ts,
                        event: SystemEvent::BackgroundTask,
                        text: format!("{verb}: {description}"),
                        data: Some(json!({"taskId": task_id, "state": state})),
                    },
                    touched,
                );
            }
            MULTIPLEX_SUBTYPE => {
                let event = message
                    .get("event")
                    .cloned()
                    .and_then(|e| serde_json::from_value::<SystemEvent>(e).ok());
                let text = message.get("text").and_then(Value::as_str).unwrap_or("");
                if let Some(event) = event
                    && !text.trim().is_empty()
                {
                    self.upsert(
                        ChatItem::System {
                            id: uuid,
                            ts,
                            event,
                            text: text.to_owned(),
                            data: message.get("data").filter(|d| !d.is_null()).cloned(),
                        },
                        touched,
                    );
                }
            }
            _ => {}
        }
    }

    /// Marks compaction `id` done (keeping its place and start time).
    fn finish_compaction(
        &mut self,
        id: &str,
        trigger: Option<CompactionTrigger>,
        pre_tokens: Option<u64>,
        touched: &mut Vec<String>,
    ) {
        let Some(ChatItem::Compaction {
            id,
            ts,
            trigger: was,
            pre_tokens: had,
            summary,
            ..
        }) = self.item(id).cloned()
        else {
            return;
        };
        self.upsert(
            ChatItem::Compaction {
                id,
                ts,
                trigger: trigger.unwrap_or(was),
                status: CompactionStatus::Done,
                pre_tokens: pre_tokens.or(had),
                summary,
            },
            touched,
        );
    }

    fn set_compaction_summary(&mut self, id: &str, text: String, touched: &mut Vec<String>) {
        if let Some(ChatItem::Compaction {
            id,
            ts,
            trigger,
            status,
            pre_tokens,
            ..
        }) = self.item(id).cloned()
        {
            self.upsert(
                ChatItem::Compaction {
                    id,
                    ts,
                    trigger,
                    status,
                    pre_tokens,
                    summary: Some(text),
                },
                touched,
            );
        }
    }

    /// Ends the current streak of API retries: a response arrived, or the
    /// turn ended (`gave_up` when it failed).
    fn close_retry(&mut self, gave_up: bool, touched: &mut Vec<String>) {
        let Some(r) = self.open_retry.take() else {
            return;
        };
        let times = if r.attempt == 1 {
            "once".to_owned()
        } else {
            format!("{} times", r.attempt)
        };
        let text = if gave_up {
            format!("The request failed after retrying {times}")
        } else {
            format!("Retried the request {times}")
        };
        let mut data = r.data;
        data["done"] = json!(true);
        self.upsert(
            ChatItem::System {
                id: r.id,
                ts: r.ts,
                event: SystemEvent::ApiRetry,
                text,
                data: Some(data),
            },
            touched,
        );
    }

    fn apply_tool_use(
        &mut self,
        block: &Value,
        ts: i64,
        parent: Option<String>,
        touched: &mut Vec<String>,
    ) {
        let Some(id) = block.get("id").and_then(Value::as_str) else {
            return;
        };
        let name = block
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("tool")
            .to_owned();
        let input = block
            .get("input")
            .cloned()
            .unwrap_or_else(|| Value::Object(Default::default()));
        let summary = summarize_tool(&name, &input, &self.root);
        let item = match self.item(id) {
            // Re-delivered tool_use: keep its place, status and output.
            Some(ChatItem::Tool {
                ts,
                status,
                output,
                duration_ms,
                output_truncated,
                ..
            }) => ChatItem::Tool {
                id: id.to_owned(),
                ts: *ts,
                name,
                summary,
                input,
                status: *status,
                output: output.clone(),
                parent_tool_use_id: parent,
                duration_ms: *duration_ms,
                output_truncated: *output_truncated,
            },
            _ => {
                self.running_tools.push(id.to_owned());
                ChatItem::Tool {
                    id: id.to_owned(),
                    ts,
                    name,
                    summary,
                    input,
                    status: ToolStatus::Running,
                    output: None,
                    parent_tool_use_id: parent,
                    duration_ms: None,
                    output_truncated: false,
                }
            }
        };
        self.upsert(item, touched);
    }

    fn apply_tool_result(&mut self, block: &Value, at: i64, touched: &mut Vec<String>) {
        let Some(tool_id) = block.get("tool_use_id").and_then(Value::as_str) else {
            return;
        };
        let Some(ChatItem::Tool {
            id,
            ts,
            name,
            summary,
            input,
            parent_tool_use_id,
            ..
        }) = self.item(tool_id).cloned()
        else {
            return;
        };
        let content = block.get("content").unwrap_or(&Value::Null);
        let is_error = block.get("is_error").and_then(Value::as_bool) == Some(true)
            || content
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|t| t.ends_with("_error"));
        let text = result_text(content);
        let output_truncated = text.chars().nth(MAX_TOOL_OUTPUT_CHARS).is_some();
        self.running_tools.retain(|t| t != tool_id);
        self.upsert(
            ChatItem::Tool {
                id,
                ts,
                name,
                summary,
                input,
                status: if is_error {
                    ToolStatus::Error
                } else {
                    ToolStatus::Done
                },
                output: (!text.is_empty()).then(|| truncate_chars(&text, MAX_TOOL_OUTPUT_CHARS)),
                parent_tool_use_id,
                duration_ms: Some(elapsed(ts, at)),
                output_truncated,
            },
            touched,
        );
    }

    /// Gives the open thinking items `keep` selects a duration ending `at`.
    fn close_thinking(
        &mut self,
        at: i64,
        keep: impl Fn(&(String, String, Option<String>)) -> bool,
        touched: &mut Vec<String>,
    ) {
        let (done, open): (Vec<_>, Vec<_>) = std::mem::take(&mut self.open_thinking)
            .into_iter()
            .partition(|t| keep(t));
        self.open_thinking = open;
        for (id, _, _) in done {
            if let Some(ChatItem::Thinking { id, ts, text, .. }) = self.item(&id).cloned() {
                self.upsert(
                    ChatItem::Thinking {
                        id,
                        ts,
                        text,
                        duration_ms: Some(elapsed(ts, at)),
                    },
                    touched,
                );
            }
        }
    }
}

/// `to − from` in ms, never negative.
fn elapsed(from: i64, to: i64) -> u64 {
    (to - from).max(0) as u64
}

/// The full text of the result of tool `tool_use_id` in `events` (stored SDK
/// messages, non-reverted first match): text blocks joined by newlines,
/// images and other non-text blocks left out. `None` without such a result.
pub fn tool_output(events: &[SessionEventRow], tool_use_id: &str) -> Option<String> {
    for row in events {
        if row.reverted_at.is_some() {
            continue;
        }
        let SessionEvent::Sdk { message } = &row.event else {
            continue;
        };
        let Some(Value::Array(blocks)) = message.get("message").and_then(|m| m.get("content"))
        else {
            continue;
        };
        for block in blocks {
            if is_result_block(block)
                && block.get("tool_use_id").and_then(Value::as_str) == Some(tool_use_id)
            {
                let content = block.get("content").unwrap_or(&Value::Null);
                return Some(match content {
                    Value::String(s) => s.clone(),
                    Value::Array(parts) => parts
                        .iter()
                        .filter_map(|b| b.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    Value::Object(_) => content
                        .get("text")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .unwrap_or_default(),
                    _ => String::new(),
                });
            }
        }
    }
    None
}

/// Whether a message `content` holds a tool result block.
fn has_result_block(content: &Value) -> bool {
    matches!(content, Value::Array(blocks) if blocks.iter().any(is_result_block))
}

/// The summary text of the CLI's synthetic message after a compaction: a
/// user message marked synthetic or compact-summary, or whose text says the
/// session continues a previous conversation. `None` for anything else.
fn compaction_summary(message: &Value) -> Option<String> {
    let content = message.get("message").and_then(|m| m.get("content"))?;
    if has_result_block(content) {
        return None;
    }
    let text = match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => return None,
    };
    let flagged = ["isSynthetic", "isCompactSummary"]
        .iter()
        .any(|k| message.get(*k).and_then(Value::as_bool) == Some(true));
    let looks_like = text.contains("continued from a previous conversation");
    (!text.trim().is_empty() && (flagged || looks_like)).then(|| text.trim().to_owned())
}

/// `tool_result`, or a server-tool result block (`web_search_tool_result`,
/// `mcp_tool_result`, ...), all of which carry `tool_use_id`.
fn is_result_block(block: &Value) -> bool {
    block.get("tool_use_id").is_some()
        && block
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| t == "tool_result" || t.ends_with("_tool_result"))
}

/// The display text of a tool result's `content`: a string, or the text of
/// its blocks joined by newlines (images become `[image]`, links `title (url)`).
fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(block_text)
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(_) => block_text(content).unwrap_or_default(),
        _ => String::new(),
    }
}

fn block_text(block: &Value) -> Option<String> {
    if let Some(t) = block.get("text").and_then(Value::as_str) {
        return Some(t.to_owned());
    }
    match block.get("type").and_then(Value::as_str) {
        Some("image") => Some("[image]".to_owned()),
        Some("document") => Some("[document]".to_owned()),
        _ => match (
            block.get("title").and_then(Value::as_str),
            block.get("url").and_then(Value::as_str),
        ) {
            (Some(title), Some(url)) => Some(format!("{title} ({url})")),
            (None, Some(url)) => Some(url.to_owned()),
            _ => block
                .get("error_code")
                .and_then(Value::as_str)
                .map(|c| format!("Error: {c}")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn result_text_shapes() {
        assert_eq!(result_text(&json!("plain")), "plain");
        assert_eq!(
            result_text(
                &json!([{"type": "text", "text": "a"}, {"type": "image", "source": {}}, {"type": "text", "text": "b"}])
            ),
            "a\n[image]\nb"
        );
        assert_eq!(
            result_text(
                &json!([{"type": "web_search_result", "title": "Rust", "url": "https://rust-lang.org"}])
            ),
            "Rust (https://rust-lang.org)"
        );
        assert_eq!(
            result_text(
                &json!({"type": "web_search_tool_result_error", "error_code": "max_uses_exceeded"})
            ),
            "Error: max_uses_exceeded"
        );
        assert_eq!(result_text(&Value::Null), "");
    }

    #[test]
    fn paging() {
        let items: Vec<ChatItem> = (0..5)
            .map(|i| ChatItem::Notice {
                id: i.to_string(),
                ts: i,
                level: NoticeLevel::Info,
                title: String::new(),
                text: None,
            })
            .collect();
        let p = page_items(&items, None, Some(2));
        assert_eq!(
            p.items.iter().map(|i| i.id()).collect::<Vec<_>>(),
            ["3", "4"]
        );
        assert!(p.has_more);
        let p = page_items(&items, Some(3), Some(2));
        assert_eq!(
            p.items.iter().map(|i| i.id()).collect::<Vec<_>>(),
            ["1", "2"]
        );
        assert!(p.has_more);
        let p = page_items(&items, Some(2), Some(10));
        assert_eq!(p.items.len(), 2);
        assert!(!p.has_more);
        let p = page_items(&items, Some(99), None);
        assert_eq!(p.items.len(), 5);
        assert!(!p.has_more);
        assert!(page_items(&[], None, None).items.is_empty());
    }
}
