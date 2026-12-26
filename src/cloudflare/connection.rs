use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use worker::{State, WebSocket};

use crate::util::window;

/// What a WebSocket carries with it across hibernation: which connection it
/// is, where the client came from (for admission limits), and when it was
/// last active (for the idle sweep).
///
/// Written with `serialize_attachment`, so it costs no storage operation and
/// is restored when the Durable Object wakes up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// Connection id used for routing.
    pub id: u32,
    /// Opaque tag of the client's address, when the edge reported one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip_tag: Option<String>,
    /// The client's autonomous system number, when the edge reported one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asn: Option<u32>,
    /// Unix seconds this attachment was last refreshed at.
    pub last_seen: u64,
    /// Quota units this socket's frames used since the usage was last saved:
    /// the part of the count a hibernation would otherwise erase.
    #[serde(default)]
    pub unsaved: u64,
    /// Subscriptions the connection holds, which raise its message limit.
    #[serde(default)]
    pub subscriptions: u32,
}

/// Frames a minute each subscription adds to a connection's message limit:
/// a wallet's apps each send their own traffic.
const MESSAGES_PER_SUBSCRIPTION: u32 = 20;

/// The per-minute message limit of a connection holding `subscriptions`;
/// a `base` of 0 leaves it disabled.
pub fn message_limit(base: u32, subscriptions: u32) -> u32 {
    if base == 0 {
        return 0;
    }
    base.saturating_add(subscriptions.saturating_mul(MESSAGES_PER_SUBSCRIPTION))
}

impl Attachment {
    /// This attachment marked active at `now`, or `None` while the stored one
    /// is less than `interval` seconds old and need not be written again.
    fn refreshed(&self, now: u64, interval: u64) -> Option<Self> {
        (now.saturating_sub(self.last_seen) >= interval).then(|| Self {
            last_seen: now,
            ..self.clone()
        })
    }
}

/// Reads a socket's attachment.
pub fn attachment_of(ws: &WebSocket) -> Option<Attachment> {
    ws.deserialize_attachment::<Attachment>().ok().flatten()
}

/// Whether a socket is open. One the relay closed stays listed as closing
/// until the client answers, which a client that lost its network never does.
pub fn is_open(ws: &WebSocket) -> bool {
    let socket: &worker::web_sys::WebSocket = ws.as_ref();
    socket.ready_state() == worker::web_sys::WebSocket::OPEN
}

/// Connection caps for a new connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdmissionLimits {
    /// Total accepted connections; `0` refuses every one.
    pub total: usize,
    /// Connections sharing one address tag; `0` disables the check.
    pub per_ip: usize,
    /// Connections sharing one autonomous system; `0` disables the check.
    pub per_asn: usize,
}

/// Verdict on a candidate connection.
#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    /// There is room for the connection.
    Accept,
    /// The client's address tag already holds its share; one of its own
    /// connections has to be closed first.
    IpAtCapacity,
    /// The client's network already holds its share.
    AsnAtCapacity,
    /// The relay itself is full; a slot has to be freed first.
    Full,
}

/// Decides whether a candidate may connect, given the attachments of the
/// connections already accepted and the number of open sockets.
pub fn admit(
    existing: &[Attachment],
    total: usize,
    candidate: &Attachment,
    limits: &AdmissionLimits,
) -> Admission {
    // Before the address: a full address may close one of its own connections
    // to get in, and this cap bounds how many closing ones that can leave.
    if limits.per_asn > 0 {
        if let Some(asn) = candidate.asn {
            let used = existing
                .iter()
                .filter(|other| other.asn == Some(asn))
                .count();
            if used >= limits.per_asn {
                return Admission::AsnAtCapacity;
            }
        }
    }

    if limits.per_ip > 0 {
        if let Some(tag) = candidate.ip_tag.as_deref() {
            let used = existing
                .iter()
                .filter(|other| other.ip_tag.as_deref() == Some(tag))
                .count();
            if used >= limits.per_ip {
                return Admission::IpAtCapacity;
            }
        }
    }

    if total >= limits.total {
        return Admission::Full;
    }

    Admission::Accept
}

pub struct ConnectionRegistry {
    /// Sockets this instance has accepted or woken, by connection id.
    connections: HashMap<u32, WebSocket>,
    /// Most recent activity seen by this instance for each connection.
    /// Attachment timestamps are refreshed at most once per interval, so the
    /// two are merged when deciding whether a connection is idle.
    last_seen: HashMap<u32, u64>,
    /// Inbound message window for each connection.
    message_windows: HashMap<u32, window::WindowCounter>,
}

impl ConnectionRegistry {
    pub fn new() -> Self {
        Self {
            connections: HashMap::new(),
            last_seen: HashMap::new(),
            message_windows: HashMap::new(),
        }
    }

    pub fn accept_and_register(&mut self, state: &State, attachment: &Attachment, ws: &WebSocket) {
        if let Err(e) = ws.serialize_attachment(attachment) {
            crate::log_warn!(
                "serialize_attachment failed for conn={}: {}",
                attachment.id,
                e
            );
        }
        state.accept_web_socket(ws);
        self.last_seen.insert(attachment.id, attachment.last_seen);
        self.connections.insert(attachment.id, ws.clone());
        crate::log_debug!("✓ conn={} registered, attachment verified", attachment.id);
    }

    pub fn insert_active(&mut self, id: u32, ws: WebSocket) {
        self.connections.insert(id, ws);
    }

    /// Records activity on `id`. The in-memory timestamp always moves; the
    /// attachment is refreshed at most once per `refresh` seconds, which is
    /// what a hibernated socket has left to report how long it has been idle.
    pub fn touch(&mut self, ws: &WebSocket, id: u32, now: u64, refresh: u64) {
        self.last_seen.insert(id, now);
        // Compared with the stored time, not the previous activity: a client
        // that is never quiet for `refresh` seconds has to be written too.
        let Some(attachment) = attachment_of(ws).and_then(|stored| stored.refreshed(now, refresh))
        else {
            return;
        };
        if let Err(e) = ws.serialize_attachment(&attachment) {
            crate::log_warn!("serialize_attachment failed for conn={}: {}", id, e);
        }
    }

    /// Connections idle for at least `min_idle` seconds at `now`, longest idle
    /// first, as `(idle_since, id)`. With an `ip_tag`, only that address's.
    ///
    /// Idle time merges this instance's record (accurate while awake) with the
    /// attachment, which lags it by up to the refresh interval: sorting on the
    /// attachment alone could hide the real longest-idle connection.
    pub fn idle_candidates(
        &self,
        attachments: &[Attachment],
        now: u64,
        min_idle: u64,
        ip_tag: Option<&str>,
    ) -> Vec<(u64, u32)> {
        let mut candidates: Vec<(u64, u32)> = attachments
            .iter()
            .filter(|attachment| ip_tag.is_none() || attachment.ip_tag.as_deref() == ip_tag)
            .map(|attachment| {
                let observed = self.last_seen.get(&attachment.id).copied();
                let seen =
                    observed.map_or(attachment.last_seen, |seen| seen.max(attachment.last_seen));
                (seen, attachment.id)
            })
            .filter(|(seen, _)| now.saturating_sub(*seen) >= min_idle)
            .collect();
        candidates.sort_unstable();
        candidates
    }

    pub fn identify(&self, ws: &WebSocket) -> Option<u32> {
        for (id, registered) in &self.connections {
            if js_sys::Object::is(registered.as_ref(), ws.as_ref()) {
                return Some(*id);
            }
        }

        let id = attachment_of(ws)?.id;
        crate::log_debug!(
            "identify: recovered conn={} from hibernation attachment",
            id
        );
        Some(id)
    }

    /// The open socket of `id`: from memory, or from the hibernated sockets
    /// the runtime still lists. `None` means it is really gone.
    pub fn find_ws_by_id(&self, state: &State, id: u32) -> Option<WebSocket> {
        self.connections.get(&id).cloned().or_else(|| {
            state
                .get_websockets()
                .into_iter()
                .find(|ws| attachment_of(ws).is_some_and(|attachment| attachment.id == id))
        })
    }

    pub fn remove(&mut self, id: u32) {
        self.connections.remove(&id);
        self.last_seen.remove(&id);
        self.message_windows.remove(&id);
    }

    /// Counts one inbound frame against the per-connection budget.
    ///
    /// The window lives in memory. Hibernation drops it, but a socket that
    /// wakes has been silent long enough for a fresh window to be the right
    /// answer, and persisting it would put a storage write in front of every
    /// frame. A reconnect gets a new id and a fresh window, so the admission
    /// caps (`CONN_MAX_PER_IP` / `_PER_ASN`) are what bound how often a
    /// client can start over.
    ///
    /// The caller decides what an exhausted budget means; this only answers.
    pub fn admit_message(&mut self, id: u32, now: u64, limit: u32) -> window::Admission {
        if limit == 0 {
            return window::Admission::Admitted;
        }

        self.message_windows
            .entry(id)
            .or_insert_with(|| window::WindowCounter::new(now))
            .admit(now, limit)
    }
}

/// How many connection ids one storage write reserves. Hibernation, after
/// about 10 s of silence, drops the rest of a block; a larger one would let
/// ids outrun the clock and in time run out of `u32`.
pub const ID_BLOCK_SIZE: u32 = 10;

/// Connection ids `first..=limit`, saved as `limit` before any is handed out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdBlock {
    pub first: u32,
    pub limit: u32,
}

/// The block after the `stored` limit, never starting below `now`.
///
/// `None` when the ids would overflow `u32`: wrapping would reuse ids that
/// hibernated sockets may still hold.
pub fn reserve_id_block(stored: Option<u32>, now: u64) -> Option<IdBlock> {
    let now = u32::try_from(now).ok()?;
    let start = stored.unwrap_or(0).max(now);
    let limit = start.checked_add(ID_BLOCK_SIZE)?;
    Some(IdBlock {
        first: start.checked_add(1)?,
        limit,
    })
}

#[cfg(test)]
#[path = "connection_test.rs"]
mod connection_test;
