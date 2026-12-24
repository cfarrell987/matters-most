use mm_api::models::*;

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

#[test]
fn channel_types_deserialize() {
    let v: Vec<ChannelType> = serde_json::from_str(&fixture("channel_types.json")).unwrap();
    assert_eq!(
        v,
        [
            ChannelType::Open,
            ChannelType::Private,
            ChannelType::Direct,
            ChannelType::Group
        ]
    );
}

#[test]
fn post_list_deserializes() {
    let l: PostList = serde_json::from_str(&fixture("post_list.json")).unwrap();
    assert_eq!(l.order.len(), 2);
    assert_eq!(l.posts["p1"].message, "hello");
    assert_eq!(l.posts["p1"].root_id, "");
    assert_eq!(l.posts["p2"].root_id, "p1");
}

#[test]
fn user_ignores_unknown_fields() {
    let u: User = serde_json::from_str(&fixture("user.json")).unwrap();
    assert_eq!(u.username, "alice");
    assert_eq!(u.nickname, "");
}

#[test]
fn unknown_channel_type_does_not_fail_the_list() {
    let v: Vec<Channel> = serde_json::from_str(
        r#"[{"id": "c1", "type": "O"}, {"id": "c2", "type": "X"}, {"id": "c3", "type": "P"}]"#,
    )
    .unwrap();
    let kinds: Vec<ChannelType> = v.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds,
        [
            ChannelType::Open,
            ChannelType::Unknown,
            ChannelType::Private
        ]
    );
}
