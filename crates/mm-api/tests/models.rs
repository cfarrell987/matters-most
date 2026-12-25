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

#[test]
fn categories_deserialize_live_shape() {
    let c: SidebarCategories = serde_json::from_str(&fixture("categories.json")).unwrap();
    let kinds: Vec<_> = c.categories.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds,
        [
            CategoryType::Favorites,
            CategoryType::Channels,
            CategoryType::DirectMessages
        ]
    );
    let sortings: Vec<_> = c.categories.iter().map(|c| c.sorting.as_str()).collect();
    assert_eq!(sortings, ["", "", "recent"]);
    assert_eq!(c.order.len(), 3);
    assert_eq!(c.order[0], c.categories[0].id);
    assert_eq!(c.categories[2].channel_ids.len(), 1);
}

#[test]
fn unknown_category_type_is_unknown() {
    let k: CategoryType = serde_json::from_str("\"something_new\"").unwrap();
    assert_eq!(k, CategoryType::Unknown);
}

#[test]
fn category_without_type_is_unknown() {
    let c: SidebarCategory = serde_json::from_str(r#"{"id": "cat1"}"#).unwrap();
    assert_eq!(c.kind, CategoryType::Unknown);
    assert_eq!(CategoryType::default(), CategoryType::Unknown);
}

#[test]
fn category_roundtrips_with_type_field() {
    let c: SidebarCategories = serde_json::from_str(&fixture("categories.json")).unwrap();
    let v = serde_json::to_value(&c.categories[1]).unwrap();
    assert_eq!(v["type"], "channels");
    assert!(v.get("kind").is_none());
    let back: SidebarCategory = serde_json::from_value(v).unwrap();
    assert_eq!(back, c.categories[1]);
}

#[test]
fn channel_member_deserializes_live_shape() {
    let m: ChannelMember = serde_json::from_str(&fixture("channel_member.json")).unwrap();
    assert_eq!(m.channel_id, "1cxo4omcnbg4mdp3osoq54ybcc");
    assert_eq!(m.mention_count, 1);
    assert_eq!(m.mention_count_root, 1);
    assert_eq!(m.notify_props.mark_unread, "all");
}

#[test]
fn channel_has_unread_counters() {
    let c: Channel = serde_json::from_str(
        r#"{"id":"c1","total_msg_count":9,"total_msg_count_root":4,"last_root_post_at":77,"delete_at":0}"#,
    )
    .unwrap();
    assert_eq!(c.total_msg_count, 9);
    assert_eq!(c.total_msg_count_root, 4);
    assert_eq!(c.last_root_post_at, 77);
    assert_eq!(c.delete_at, 0);
}

#[test]
fn rich_post_fixture_decodes_metadata() {
    let p: Post = serde_json::from_str(&fixture("post_rich.json")).unwrap();
    assert_eq!(p.file_ids.len(), 1);
    assert_eq!(p.metadata.files.len(), 1);
    let f = &p.metadata.files[0];
    assert_eq!(f.name, "red.png");
    assert_eq!((f.width, f.height), (64, 48));
    assert_eq!(f.mime_type, "image/png");
    assert!(f.has_preview_image);
    assert_eq!(p.metadata.emojis.len(), 1);
    assert_eq!(p.metadata.emojis[0].name, "redsq");
    assert_eq!(p.metadata.embeds[0].kind, "message_attachment");
    assert_eq!(p.props["attachments"][0]["title"], "Title");
}

#[test]
fn image_link_fixture_has_dims() {
    let p: Post = serde_json::from_str(&fixture("post_image_link.json")).unwrap();
    let url = &p.metadata.embeds[0].url;
    assert_eq!(p.metadata.images[url].width, 800);
    assert_eq!(p.metadata.images[url].height, 600);
    assert_eq!(p.metadata.images[url].format, "png");
    assert_eq!(p.metadata.embeds[0].kind, "image");
}

#[test]
fn system_post_fixture_kind() {
    let p: Post = serde_json::from_str(&fixture("post_system_header.json")).unwrap();
    assert_eq!(p.kind, "system_header_change");
}

#[test]
fn post_list_fixture_still_decodes() {
    let l: PostList = serde_json::from_str(&fixture("post_list.json")).unwrap();
    assert_eq!(l.posts["p1"].metadata, PostMetadata::default());
    assert!(l.posts["p2"].file_ids.is_empty());
}

#[test]
fn post_participants_null_is_empty() {
    let p: Post =
        serde_json::from_str(r#"{"id":"p1","participants":null,"reply_count":2}"#).unwrap();
    assert!(p.participants.is_empty());
    assert_eq!(p.reply_count, 2);
    let p: Post =
        serde_json::from_str(r#"{"id":"p1","participants":[{"id":"u1","username":"a"}]}"#).unwrap();
    assert_eq!(p.participants[0].id, "u1");
}

#[test]
fn post_thread_fields_default_when_absent() {
    let p: Post = serde_json::from_str(r#"{"id":"p1"}"#).unwrap();
    assert_eq!((p.reply_count, p.last_reply_at), (0, 0));
    assert_eq!(p.is_following, None);
    assert!(p.participants.is_empty());
    let l: PostList = serde_json::from_str(r#"{"order":[],"posts":{}}"#).unwrap();
    assert!(!l.has_next);
}

#[test]
fn post_reactions_decode() {
    let p: Post = serde_json::from_str(
        r#"{"id":"p1","edit_at":9,"metadata":{"reactions":[{"user_id":"u1","post_id":"p1","emoji_name":"+1","create_at":4,"remote_id":"x"}]}}"#,
    )
    .unwrap();
    assert_eq!(p.edit_at, 9);
    assert_eq!(
        p.metadata.reactions,
        vec![Reaction {
            user_id: "u1".into(),
            post_id: "p1".into(),
            emoji_name: "+1".into(),
            channel_id: String::new(),
            create_at: 4,
        }]
    );
}

#[test]
fn post_reactions_null_is_empty() {
    let p: Post = serde_json::from_str(r#"{"id":"p1","metadata":{"reactions":null}}"#).unwrap();
    assert!(p.metadata.reactions.is_empty());
    let p: Post = serde_json::from_str(r#"{"id":"p1"}"#).unwrap();
    assert_eq!(p.edit_at, 0);
}

#[test]
fn client_config_typing_fields() {
    let c: ClientConfig = serde_json::from_str(
        r#"{"PostEditTimeLimit":"-1","EnableUserTypingMessages":"true","TimeBetweenUserTypingUpdatesMilliseconds":"5000"}"#,
    )
    .unwrap();
    assert_eq!(c.post_edit_time_limit, "-1");
    assert_eq!(c.enable_user_typing_messages, "true");
    assert_eq!(c.typing_interval_ms, "5000");
    assert_eq!(ClientConfig::default().typing_interval_ms, "");
}

#[test]
fn user_notify_props_decode() {
    let u: User = serde_json::from_str(
        r#"{"id":"u1","notify_props":{"channel":"true","comments":"never","desktop":"mention",
            "desktop_sound":"true","desktop_threads":"all","first_name":"false","mention_keys":""}}"#,
    )
    .unwrap();
    assert_eq!(u.notify_props.desktop, "mention");
    assert_eq!(u.notify_props.channel, "true");
    assert_eq!(u.notify_props.desktop_sound, "true");
    assert_eq!(u.notify_props.mention_keys, "");
}

#[test]
fn member_notify_props_decode() {
    let m: ChannelMember = serde_json::from_str(
        r#"{"channel_id":"c1","notify_props":{"channel_auto_follow_threads":"off","desktop":"default",
            "email":"default","ignore_channel_mentions":"default","mark_unread":"all","push":"default"}}"#,
    )
    .unwrap();
    assert_eq!(m.notify_props.desktop, "default");
    assert_eq!(m.notify_props.mark_unread, "all");
    assert_eq!(m.notify_props.ignore_channel_mentions, "default");
    assert_eq!(m.notify_props.desktop_sound, "");
}

#[test]
fn client_config_username_override() {
    let c: ClientConfig = serde_json::from_str(r#"{"EnablePostUsernameOverride":"true"}"#).unwrap();
    assert_eq!(c.enable_post_username_override, "true");
}
