use serde_json::Value;
use std::collections::HashMap;

pub(crate) struct RangeCandidate {
    pub(crate) age_ms: i64,
    pub(crate) method: String,
    pub(crate) status: u16,
    pub(crate) range: Option<String>,
    pub(crate) advertised_length: Option<u64>,
}

pub(crate) fn join_stalls_to_ranges(events: &[Value]) -> Vec<(usize, Option<RangeCandidate>)> {
    let mut result = Vec::new();
    let mut served_by_entry: HashMap<&str, Vec<(i64, &Value)>> = HashMap::new();
    for (stall_index, event) in events.iter().enumerate() {
        if event.get("event").and_then(Value::as_str) == Some("media.served") {
            if let Some(data) = event.get("data") {
                if data.get("method").and_then(Value::as_str) == Some("GET") {
                    if let (Some(entry), Some(ts)) = (
                        data.get("entry_id").and_then(Value::as_str),
                        event.get("ts").and_then(Value::as_i64),
                    ) {
                        served_by_entry.entry(entry).or_default().push((ts, event));
                    }
                }
            }
            continue;
        }
        let category = event.get("event").and_then(Value::as_str);
        if !matches!(category, Some("ui.playback.state" | "ui.playback.seek")) {
            continue;
        }
        let Some(message) = event
            .get("data")
            .and_then(|d| d.get("message"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let Ok(message) = serde_json::from_str::<Value>(message) else {
            continue;
        };
        if category == Some("ui.playback.state")
            && !matches!(
                message.get("reason").and_then(Value::as_str),
                Some("stalled" | "waiting")
            )
        {
            continue;
        }
        let Some(entry) = message.get("entry_id").and_then(Value::as_str) else {
            result.push((stall_index, None));
            continue;
        };
        let Some(stall_ts) = event.get("ts").and_then(Value::as_i64) else {
            result.push((stall_index, None));
            continue;
        };
        let candidate = served_by_entry.get(entry).and_then(|candidates| {
            candidates.iter().rev().find_map(|(ts, served)| {
                let age = stall_ts.checked_sub(*ts)?;
                if !(0..=60_000).contains(&age) {
                    return None;
                }
                Some((age, served))
            })
        });
        let range = candidate.map(|(age, served)| {
            let data = &served["data"];
            RangeCandidate {
                age_ms: age,
                method: "GET".to_owned(),
                status: data
                    .get("status")
                    .and_then(Value::as_u64)
                    .and_then(|v| u16::try_from(v).ok())
                    .unwrap_or(0),
                range: data.get("range").and_then(Value::as_str).map(str::to_owned),
                advertised_length: data
                    .get("content_length")
                    .and_then(Value::as_str)
                    .and_then(|v| v.parse().ok()),
            }
        });
        result.push((stall_index, range));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn served(ts: i64, entry: &str, method: &str) -> Value {
        json!({"ts":ts,"event":"media.served","data":{"entry_id":entry,"method":method,"status":206,"range":"bytes=0-1","content_length":"2"}})
    }
    fn stall(ts: i64, entry: &str) -> Value {
        json!({"ts":ts,"event":"ui.playback.state","data":{"message":format!(r#"{{"reason":"stalled","entry_id":"{entry}"}}"#)}})
    }

    #[test]
    fn join_picks_latest_preceding_get_for_exact_entry() {
        let events = vec![served(1, "a", "GET"), served(2, "a", "GET"), stall(3, "a")];
        let joined = join_stalls_to_ranges(&events);
        assert_eq!(joined[0].0, 2);
        assert_eq!(joined[0].1.as_ref().unwrap().age_ms, 1);
    }

    #[test]
    fn join_also_annotates_seek_outcomes_for_exact_entry() {
        let seek = json!({"ts":3,"event":"ui.playback.seek","data":{"message":r#"{"seek_id":1,"seek_outcome":"ignored","entry_id":"a"}"#}});
        let joined = join_stalls_to_ranges(&[served(1, "a", "GET"), served(2, "b", "GET"), seek]);
        let range = joined[0].1.as_ref().unwrap();
        assert_eq!((range.status, range.age_ms), (206, 2));
    }

    #[test]
    fn join_rejects_other_entry_head_stale_and_future() {
        let events = vec![
            served(0, "a", "GET"),
            served(2, "b", "GET"),
            served(3, "a", "HEAD"),
            stall(60_001, "a"),
        ];
        assert!(join_stalls_to_ranges(&events)[0].1.is_none());
        let events = vec![served(4, "a", "GET"), stall(3, "a")];
        assert!(join_stalls_to_ranges(&events)[0].1.is_none());
    }

    #[test]
    fn join_tolerates_malformed_ui_message() {
        let events = vec![json!({"ts":1,"event":"ui.playback.state","data":{"message":"{"}})];
        assert!(join_stalls_to_ranges(&events).is_empty());
    }

    #[test]
    fn equal_timestamps_keep_log_order() {
        let events = vec![served(1, "a", "GET"), served(1, "a", "GET"), stall(1, "a")];
        assert_eq!(
            join_stalls_to_ranges(&events)[0].1.as_ref().unwrap().age_ms,
            0
        );
    }

    #[test]
    fn join_requires_entry_id_never_video_id() {
        let events = vec![
            served(1, "video.720", "GET"),
            json!({"ts":2,"event":"ui.playback.state","data":{"message":r#"{"reason":"stalled","video_id":"video"}"#}}),
        ];
        assert!(join_stalls_to_ranges(&events)[0].1.is_none());
    }
}
