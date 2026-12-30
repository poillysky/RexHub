use crate::organizer::*;

#[test]
fn index_helpers() {
    assert_eq!(
        crate::tg::parse_flood_wait("rpc error 420: FLOOD_WAIT (value: 31)"),
        Some(31)
    );
    assert_eq!(crate::tg::parse_flood_wait("other error"), None);

    let dir = std::env::temp_dir().join(format!("rexhub-tg-local-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("#tag")).unwrap();
    std::fs::write(dir.join("#tag/photo_123.jpg"), b"x").unwrap();
    std::fs::write(dir.join("#tag/name_456_1.mp4"), b"xx").unwrap();
    std::fs::write(dir.join("#tag/photo_789.jpg.part"), b"x").unwrap();
    let known: std::collections::HashSet<i64> = [123i64, 456, 789].into_iter().collect();
    let found = collect_local_message_ids(&dir, Some(&known));
    assert!(found.contains(&123));
    assert!(found.contains(&456));
    assert!(!found.contains(&789));

    let (p, done) = resolve_download_path(&dir.join("#tag"), "name_456_1.mp4", 456, 2);
    assert!(done);
    assert_eq!(p.file_name().unwrap().to_str().unwrap(), "name_456_1.mp4");
    let found_file = find_local_file_for_message(&dir, 456, 2).unwrap();
    assert_eq!(
        found_file.file_name().unwrap().to_str().unwrap(),
        "name_456_1.mp4"
    );
    let (p2, done2) = resolve_download_path(&dir, "new.mp4", 999, 100);
    assert!(!done2);
    assert_eq!(p2.file_name().unwrap().to_str().unwrap(), "new.mp4");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn index_meta_full_clear_and_exact_counts() {
    let path = std::env::temp_dir().join(format!(
        "rexhub-tg-index-{}-{}.db",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let pool = crate::db::open_db(&path).await.unwrap();
    crate::db::upsert_media_index_item(&pool, "c1", 10, "cap #a", &["a".into()], None, "video", "")
        .await
        .unwrap();
    assert_eq!(crate::db::count_media_index(&pool, "c1").await.unwrap(), 1);
    crate::db::clear_chat_index(&pool, "c1").await.unwrap();
    assert_eq!(crate::db::count_media_index(&pool, "c1").await.unwrap(), 0);
    crate::db::upsert_media_index_item(&pool, "c1", 20, "", &[], None, "video", "")
        .await
        .unwrap();
    crate::db::upsert_media_index_item(
        &pool,
        "c1",
        30,
        "#next",
        &["next".into()],
        None,
        "video",
        "",
    )
    .await
    .unwrap();
    let updated = crate::db::backfill_empty_video_captions(&pool, "c1", "#next", 10, 30)
        .await
        .unwrap();
    assert_eq!(updated, vec![20]);
    let tags: Vec<String> =
        sqlx::query_scalar("SELECT tag FROM chat_tag_map WHERE chat_id='c1' AND message_id=20")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(tags, vec!["next".to_string()]);
    pool.close().await;
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn monitor_gap_query_filters() {
    let path = std::env::temp_dir().join(format!(
        "rexhub-tg-gap-{}-{}.db",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let pool = crate::db::open_db(&path).await.unwrap();
    crate::db::upsert_media_index_item(
        &pool,
        "c1",
        1,
        "hello #a #b",
        &["a".into(), "b".into()],
        None,
        "video",
        "2026-12-01 10:00:00",
    )
    .await
    .unwrap();
    crate::db::upsert_media_index_item(
        &pool,
        "c1",
        2,
        "world #a",
        &["a".into()],
        None,
        "photo",
        "2026-12-01 10:00:01",
    )
    .await
    .unwrap();
    crate::db::upsert_media_index_item(
        &pool,
        "c1",
        3,
        "done #a",
        &["a".into()],
        None,
        "video",
        "2026-12-01 10:00:02",
    )
    .await
    .unwrap();
    crate::db::mark_downloaded(&pool, 7, 3, "c1", "t", "f", "/x", "video", 1, "done", None)
        .await
        .unwrap();
    let gaps = crate::db::list_index_gap_rows(
        &pool,
        7,
        "c1",
        &["a".into()],
        "any",
        &[],
        "any",
        &["video".into()],
        0,
        "oldest_first",
    )
    .await
    .unwrap();
    let ids: Vec<i64> = gaps.iter().map(|g| g.message_id).collect();
    assert_eq!(ids, vec![1]);
    let gaps_all = crate::db::list_index_gap_rows(
        &pool,
        7,
        "c1",
        &["a".into(), "b".into()],
        "all",
        &["hello".into()],
        "all",
        &[],
        0,
        "added_first",
    )
    .await
    .unwrap();
    let ids: Vec<i64> = gaps_all.iter().map(|g| g.message_id).collect();
    assert_eq!(ids, vec![1]);
    let (items, total) = crate::db::list_task_index_files(
        &pool,
        7,
        "c1",
        &["a".into()],
        "any",
        &[],
        "any",
        &[],
        false,
        false,
        10,
        0,
    )
    .await
    .unwrap();
    assert_eq!(total, 3);
    assert_eq!(items.len(), 3);
    let (queue_items, queue_total) = crate::db::list_task_index_files(
        &pool,
        7,
        "c1",
        &["a".into()],
        "any",
        &[],
        "any",
        &[],
        true,
        false,
        10,
        0,
    )
    .await
    .unwrap();
    assert_eq!(queue_total, 2);
    assert_eq!(queue_items.len(), 2);
    // done 列表口径：索引命中且任务 done / 群组完成
    let (done_items, done_total) = crate::db::list_task_done_items(
        &pool,
        7,
        "c1",
        &["a".into()],
        "any",
        &[],
        "any",
        &["video".into()],
        10,
        0,
    )
    .await
    .unwrap();
    assert_eq!(done_total, 1);
    assert_eq!(done_items.len(), 1);
    assert_eq!(done_items[0]["message_id"], 3);
    let done_count =
        crate::db::count_index_done(&pool, 7, "c1", &["a".into()], "any", &[], "any", &[])
            .await
            .unwrap();
    assert_eq!(done_count, 1);
    pool.close().await;
    let _ = std::fs::remove_file(&path);
}

#[test]
fn dead_temp_dirs_cleanup() {
    let root = std::env::temp_dir().join(format!("rexhub-tg-deadtemp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let downloads = root.join("telegram-downloads");
    let temp = root.join("telegram-temp");
    std::fs::create_dir_all(downloads.join("存活群")).unwrap();
    // 存活群：一个可续传 .part、一个零字节 .part、一个非 .part、一个空壳子目录、
    // 一个成品已存在的 .part
    std::fs::create_dir_all(temp.join("存活群/空壳子")).unwrap();
    std::fs::write(temp.join("存活群/a.mp4.part"), b"data").unwrap();
    std::fs::write(temp.join("存活群/b.mp4.part"), b"").unwrap();
    std::fs::write(temp.join("存活群/note.txt"), b"x").unwrap();
    std::fs::write(downloads.join("存活群/done.mp4"), b"done").unwrap();
    std::fs::write(temp.join("存活群/done.mp4.part"), b"data").unwrap();
    // 已删除任务的孤儿群：即使有 .part 也不再可续录，整体清理
    std::fs::create_dir_all(temp.join("已删群")).unwrap();
    std::fs::write(temp.join("已删群/c.mp4.part"), b"data").unwrap();
    // 运行中群：即使有零字节文件也整体跳过
    std::fs::create_dir_all(temp.join("运行中群")).unwrap();
    std::fs::write(temp.join("运行中群/d.mp4.part"), b"").unwrap();

    let known: std::collections::HashSet<String> = ["存活群".to_string(), "运行中群".to_string()]
        .into_iter()
        .collect();
    let mut running = std::collections::HashSet::new();
    running.insert("运行中群".to_string());
    let removed = crate::progress::cleanup_dead_temp_dirs(&downloads, &known, &running);
    assert!(removed > 0);
    assert!(temp.join("存活群/a.mp4.part").is_file());
    assert!(!temp.join("存活群/b.mp4.part").exists());
    assert!(!temp.join("存活群/note.txt").exists());
    assert!(!temp.join("存活群/空壳子").exists());
    assert!(!temp.join("存活群/done.mp4.part").exists());
    assert!(!temp.join("已删群").exists());
    assert!(temp.join("运行中群/d.mp4.part").is_file());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn folder_rules() {
    let mut blacklist = std::collections::HashSet::new();
    blacklist.insert("推荐".to_string());
    let parts = resolve_folder_parts("#风流狗尾巴 7.18自录", Some("VID_20260718.mp4"), &blacklist);
    assert_eq!(
        parts,
        vec!["风流狗尾巴".to_string(), "2026.7.18".to_string()]
    );
    let parts = resolve_folder_parts("没有标签", None, &blacklist);
    assert_eq!(parts, vec!["_未分类".to_string()]);
}

#[test]
fn tag_union_merge_and_expand() {
    let blacklist = std::collections::HashSet::new();
    let groups = vec![
        vec!["1".to_string(), "2".to_string()],
        vec!["2".to_string(), "3".to_string()],
        vec!["风流狗尾巴".to_string()],
    ];
    let map = build_tag_folder_map_from_groups(&groups, None, &blacklist);
    assert_eq!(map.get("1").map(String::as_str), Some("1 2 3"));
    assert_eq!(map.get("3").map(String::as_str), Some("1 2 3"));
    assert_eq!(
        map.get("风流狗尾巴").map(String::as_str),
        Some("风流狗尾巴")
    );
    let folder = canonical_tag_folder(None, &["1".to_string()], Some(&map), &blacklist);
    assert_eq!(folder, "1 2 3");
    let expanded = expand_tags_via_cooccurrence(&["1".to_string()], &groups, &blacklist);
    assert_eq!(expanded, vec!["1", "2", "3"]);
}

#[test]
fn merge_related_disk_folders() {
    let blacklist = std::collections::HashSet::new();
    let dir = std::env::temp_dir().join(format!("rexhub-tg-merge-{}", std::process::id()));
    let a = dir.join("#1");
    let b = dir.join("#2");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(a.join("2026.7.18")).unwrap();
    std::fs::create_dir_all(b.join("2026.7.19")).unwrap();
    std::fs::write(a.join("2026.7.18/f1.mp4"), b"a").unwrap();
    std::fs::write(b.join("2026.7.19/f2.mp4"), b"b").unwrap();
    let groups = vec![vec!["1".to_string(), "2".to_string()]];
    let moves = merge_related_tag_folders(&dir, &groups, &blacklist);
    assert!(!moves.is_empty());
    let merged = dir.join("1 2");
    assert!(merged.join("2026.7.18/f1.mp4").is_file());
    assert!(merged.join("2026.7.19/f2.mp4").is_file());
    assert!(!dir.join("#1").exists());
    assert!(!dir.join("#2").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn manual_tag_links_roundtrip() {
    let path = std::env::temp_dir().join(format!(
        "rexhub-tg-links-{}-{}.db",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let pool = crate::db::open_db(&path).await.unwrap();
    let links =
        crate::db::add_manual_tag_link(&pool, "chat1", &serde_json::json!(["TagA", "TagB"]))
            .await
            .unwrap();
    assert_eq!(links, vec![vec!["TagA".to_string(), "TagB".to_string()]]);
    let links =
        crate::db::add_manual_tag_link(&pool, "chat1", &serde_json::json!(["TagB", "TagC"]))
            .await
            .unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].len(), 3);
    let links = crate::db::remove_manual_tag_link(
        &pool,
        "chat1",
        &serde_json::json!(["TagA", "TagB", "TagC"]),
    )
    .await
    .unwrap();
    assert!(links.is_empty());
    pool.close().await;
    let _ = std::fs::remove_file(&path);
}

#[test]
fn filter_rules() {
    let mut blacklist = std::collections::HashSet::new();
    blacklist.insert("推荐".to_string());
    assert!(matches_include_tags(
        "#a #b hi",
        &["a".into()],
        "any",
        &blacklist
    ));
    assert!(!matches_include_tags(
        "#a hi",
        &["b".into()],
        "any",
        &blacklist
    ));
    assert!(matches_keywords("hello world", &["world".into()], "any"));
    assert!(matches_file_size(100, 0, 200));
    assert!(!matches_file_size(300, 0, 200));
    assert!(matches_file_formats(
        "mp4",
        "video",
        &serde_json::json!(["mp4"])
    ));
    assert!(!matches_file_formats(
        "mkv",
        "video",
        &serde_json::json!(["mp4"])
    ));
}

#[test]
fn mode_and_layout_helpers() {
    assert_eq!(normalize_download_mode("all"), "sequential");
    assert_eq!(normalize_download_mode("date"), "sequential");
    assert_eq!(normalize_download_mode("tags"), "monitor");
    assert_eq!(normalize_download_mode("monitor"), "monitor");
    assert_eq!(message_id_from_filename("photo_123.jpg"), Some(123));
    assert_eq!(message_id_from_filename("name_456_1.mp4.part"), Some(456));
    assert_eq!(message_id_from_filename("no-id.mp4"), None);
    assert!(looks_like_date_folder("7.11"));
    assert!(looks_like_date_folder("2025.7.11-2025.7.14"));
    assert!(!looks_like_date_folder("#tag"));

    let dir = std::env::temp_dir().join(format!("rexhub-tg-layout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("#tag/2025.7.11")).unwrap();
    std::fs::write(dir.join("#tag/2025.7.11/a.mp4"), b"a").unwrap();
    std::fs::create_dir_all(dir.join("video")).unwrap();
    std::fs::write(dir.join("video/b.mp4"), b"b").unwrap();
    let moves = reorganize_group_to_tag_layout(&dir);
    assert!(!moves.is_empty());
    assert!(dir.join("#tag/a.mp4").is_file());
    assert!(dir.join("_未分类/b.mp4").is_file());
    assert!(!dir.join("video").exists());
    assert!(!dir.join("#tag/2025.7.11").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
