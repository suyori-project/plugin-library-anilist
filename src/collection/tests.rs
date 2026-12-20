use super::*;
use serde_json::{Value, json};

fn entry(id: i64) -> Value {
    json!({"id":id+200,"mediaId":id,"status":"CURRENT","progress":2, "repeat":0, "private":false,"updatedAt":100+id})
}

fn page(entries: Vec<Value>, more: bool) -> MediaListCollectionNode {
    serde_json::from_value(json!({
        "hasNextChunk":more,
        "lists":[{"name":"Watching","isCustomList":false,"entries":entries}]
    }))
    .unwrap()
}

fn parse(entry: Value) -> Result<RemoteLibraryEntry, AniListError> {
    let mut s = Snapshot::default();
    s.append(page(vec![entry], false), 1)?;
    Ok(s.finish()?.0.pop().unwrap())
}

#[test]
fn omitted_empty_and_present_values_remain_distinct() {
    let missing = parse(entry(7)).unwrap();
    assert!(!missing.clear_notes && !missing.clear_custom_lists && !missing.clear_score);
    assert!(
        missing.notes.is_empty()
            && missing.score_normalized.is_none()
            && missing.custom_lists.is_empty()
    );
    for (note, lists) in [
        (json!(""), json!([])),
        (Value::Null, json!({"Picks":false})),
    ] {
        let mut node = entry(7);
        node["score"] = json!(0);
        node["notes"] = note;
        node["customLists"] = lists;
        let cleared = parse(node).unwrap();
        assert!(cleared.clear_notes && cleared.clear_custom_lists && cleared.clear_score);
        assert!(cleared.score_normalized.is_none());
    }
    let mut node = entry(7);
    node["score"] = json!(70);
    node["notes"] = json!("keep");
    node["customLists"] = json!([{"name":"One","enabled":false},{"name":"Two","enabled":true}]);
    let present = parse(node).unwrap();
    assert_eq!(present.notes, "keep");
    assert_eq!(present.score_normalized, Some(70));
    assert_eq!(present.custom_lists, ["Two"]);
    assert!(!present.clear_notes && !present.clear_custom_lists && !present.clear_score);
}

#[test]
fn empty_is_authoritative_only_with_a_complete_first_page() {
    let empty: MediaListCollectionNode =
        serde_json::from_value(json!({"hasNextChunk":false,"lists":[]})).unwrap();
    let mut s = Snapshot::default();
    s.append(empty, 1).unwrap();
    assert!(s.finish().unwrap().0.is_empty());
    for bad in [
        json!({}),
        json!({"lists":[]}),
        json!({"hasNextChunk":false}),
        json!({"hasNextChunk":false,"lists":[{"isCustomList":false}]}),
        json!({"hasNextChunk":false,"lists":[{"entries":[]}]}),
        json!({"hasNextChunk":false,"lists":[{"isCustomList":true,"entries":[{"id":123}]}]}),
    ] {
        assert!(serde_json::from_value::<MediaListCollectionNode>(bad).is_err());
    }
    assert!(Snapshot::default().append(page(vec![], true), 1).is_err());
    let mut s = Snapshot::default();
    s.append(page(vec![entry(1)], true), 1).unwrap();
    assert!(s.append(page(vec![], false), 2).is_err());
}

#[test]
fn malformed_values_do_not_become_clears() {
    for (key, val) in [
        ("score", json!(101)),
        ("score", json!(-1)),
        ("mediaId", json!(0)),
        ("id", json!(-4)),
        ("customLists", json!({"List":"false"})),
        ("customLists", json!([{"name":"Bad"}])),
        ("customLists", json!([false])),
        ("customLists", json!({"":false})),
        ("updatedAt", json!(0)),
        ("status", json!("UNRECOGNIZED")),
    ] {
        let mut node = entry(1);
        node[key] = val;
        assert!(parse(node).is_err(), "{key}");
    }
}

#[test]
fn duplicate_membership_is_merged_across_distinct_groups_only() {
    let mut item = entry(7);
    item["customLists"] = json!({"Picks":true});
    let mut s = Snapshot::default();
    s.append(page(vec![item.clone()], true), 1).unwrap();
    let mut second = page(vec![item.clone()], false);
    second.lists[0].is_custom_list = true;
    second.lists[0].name = Some("Picks".into());
    s.append(second, 2).unwrap();
    let (entries, _) = s.finish().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].custom_lists, ["Picks"]);
    assert!(!entries[0].clear_custom_lists);
    let mut s = Snapshot::default();
    s.append(page(vec![item.clone()], true), 1).unwrap();
    assert!(s.append(page(vec![item], false), 2).is_err());
}

#[test]
fn reject_changes_and_id_collisions_while_reading() {
    for (field, value) in [("progress", 3), ("id", 407), ("mediaId", 10)] {
        let mut snapshot = Snapshot::default();
        snapshot.append(page(vec![entry(7)], true), 1).unwrap();
        let mut node = entry(7);
        node[field] = json!(value);
        let mut last = page(vec![node], false);
        last.lists[0].is_custom_list = true;
        assert!(snapshot.append(last, 2).is_err());
    }
}

#[test]
fn collection_at_provider_limit_cannot_trigger_deletion_diffs() {
    let mut s = Snapshot::default();
    for chunk in 1..=22 {
        let start = i64::from(chunk - 1) * 500 + 1;
        let items = (start..start + 500).map(entry).collect();
        let result = s.append(page(items, chunk < 22), chunk);
        if chunk < 22 {
            result.unwrap();
        } else {
            assert!(matches!(result, Err(AniListError::FailedPrecondition(_))));
        }
    }
}
