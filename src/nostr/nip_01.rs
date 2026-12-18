use crate::nostr::{Event, Filter};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::rc::Rc;

/// A fully validated NIP-01 client message after [`ClientMessage::from_json`].
#[derive(Debug, Clone)]
pub enum ClientMessage {
    /// `["EVENT", event]` — publish an event.
    Event(Event),
    /// `["REQ", sub_id, filter, ...]` — subscribe with one or more filters.
    Req(String, Vec<Filter>),
    /// `["CLOSE", sub_id]` — end a subscription.
    Close(String),
    /// A `REQ` whose subscription id parses but whose filters do not, with the
    /// reason to send in `CLOSED`.
    BadReq(String, String),
}

/// Filter fields the relay applies. Any other would be ignored, so the client
/// would get events it did not ask for.
const FILTER_FIELDS: [&str; 8] = [
    "ids", "authors", "kinds", "#p", "#e", "since", "until", "limit",
];

fn parse_filter(raw: &RawValue) -> Result<Filter, String> {
    let parse_failed = |e: serde_json::Error| format!("invalid: parse failed: {e}");
    let fields: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(raw.get()).map_err(parse_failed)?;
    if let Some(field) = fields.keys().find(|f| !FILTER_FIELDS.contains(&f.as_str())) {
        return Err(format!(
            "unsupported: filter field {}",
            crate::util::short(field, 32)
        ));
    }
    serde_json::from_value(serde_json::Value::Object(fields)).map_err(parse_failed)
}

#[derive(Deserialize)]
struct PartialEvent {
    id: String,
}

/// The event id of an `EVENT` frame that did not parse, so its `OK false` can
/// name the event; `None` when the text is no such frame or the id is unreadable.
pub fn event_id_of(text: &str) -> Option<String> {
    let arr: Vec<&RawValue> = serde_json::from_str(text).ok()?;
    let msg_type: String = serde_json::from_str(arr.first()?.get()).ok()?;
    if msg_type != "EVENT" {
        return None;
    }
    let event: PartialEvent = serde_json::from_str(arr.get(1)?.get()).ok()?;
    Some(event.id)
}

impl ClientMessage {
    /// Parses a NIP-01 client message array (full validation included).
    ///
    /// # Errors
    ///
    /// Returns a descriptive message string when the text is not valid
    /// JSON, not an array, or fails NIP-01 framing rules.
    pub fn from_json(text: &str) -> Result<Self, String> {
        let arr: Vec<&RawValue> = serde_json::from_str(text).map_err(|e| e.to_string())?;

        if arr.is_empty() {
            return Err("empty message".to_string());
        }

        let msg_type: String = serde_json::from_str(arr[0].get()).map_err(|e| e.to_string())?;

        match msg_type.as_str() {
            "EVENT" if arr.len() >= 2 => {
                let event: Event = serde_json::from_str(arr[1].get()).map_err(|e| e.to_string())?;
                Ok(Self::Event(event))
            }
            "REQ" if arr.len() >= 2 => {
                let sub_id: String =
                    serde_json::from_str(arr[1].get()).map_err(|e| e.to_string())?;
                if arr.len() == 2 {
                    return Ok(Self::BadReq(sub_id, "invalid: REQ needs a filter".into()));
                }
                match arr[2..].iter().map(|raw| parse_filter(raw)).collect() {
                    Ok(filters) => Ok(Self::Req(sub_id, filters)),
                    Err(reason) => Ok(Self::BadReq(sub_id, reason)),
                }
            }
            "CLOSE" if arr.len() >= 2 => {
                let sub_id: String =
                    serde_json::from_str(arr[1].get()).map_err(|e| e.to_string())?;
                Ok(Self::Close(sub_id))
            }
            v => Err(format!("unknown message type: {v}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// A relay-to-client NIP-01 message; serialized to the WebSocket with
/// [`RelayMessage::to_json`]. The relay only ever sends these, so there is no
/// parser.
pub enum RelayMessage {
    /// `OK` — acknowledgment of an accepted/rejected event.
    Ok(String, bool, String),
    /// `EVENT` — an event delivered for a subscription. Shared, because one
    /// event may go to many subscriptions.
    Event(String, Rc<Event>),
    /// `EOSE` — end of stored events for a subscription.
    Eose(String),
    /// `NOTICE` — human-readable relay notice.
    Notice(String),
    /// `CLOSED` — relay ended a subscription (e.g. connection lost).
    Closed(String, String),
}

impl RelayMessage {
    /// Serializes this message to its NIP-01 JSON wire form.
    pub fn to_json(&self) -> String {
        match self {
            Self::Ok(id, ok, msg) => serde_json::json!(["OK", id, ok, msg]).to_string(),
            Self::Event(sub_id, event) => {
                serde_json::json!(["EVENT", sub_id, event.as_ref()]).to_string()
            }
            Self::Eose(sub_id) => serde_json::json!(["EOSE", sub_id]).to_string(),
            Self::Notice(msg) => serde_json::json!(["NOTICE", msg]).to_string(),
            Self::Closed(sub_id, msg) => serde_json::json!(["CLOSED", sub_id, msg]).to_string(),
        }
    }

    /// One short log line for this message, without the event's content,
    /// tags, signature or full keys.
    pub fn log_summary(&self) -> String {
        use crate::util::{short, LOG_TEXT_BYTES};
        match self {
            Self::Ok(id, ok, msg) if msg.is_empty() => format!("OK id={} {ok}", short(id, 8)),
            Self::Ok(id, ok, msg) => {
                format!(
                    "OK id={} {ok}: {}",
                    short(id, 8),
                    short(msg, LOG_TEXT_BYTES)
                )
            }
            Self::Event(sub_id, event) => format!(
                "EVENT sub={} kind={} id={}",
                short(sub_id, 16),
                event.kind,
                short(&event.id, 8)
            ),
            Self::Eose(sub_id) => format!("EOSE sub={}", short(sub_id, 16)),
            Self::Notice(msg) => format!("NOTICE {}", short(msg, LOG_TEXT_BYTES)),
            Self::Closed(sub_id, msg) => format!(
                "CLOSED sub={}: {}",
                short(sub_id, 16),
                short(msg, LOG_TEXT_BYTES)
            ),
        }
    }
}

#[cfg(test)]
#[path = "nip_01_test.rs"]
mod nip_01_test;
