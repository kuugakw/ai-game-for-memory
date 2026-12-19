use std::fs;

use ai_game_for_memory::{util, MemoryError, MemoryHub, RememberRequest, RememberStatus};

#[test]
fn corrupt_knowledge_file_is_never_silently_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let path;
    {
        let mut hub = MemoryHub::open(dir.path()).unwrap();
        let doc = hub
            .remember(
                RememberRequest::new("原始知识点", "lore")
                    .doc_id("fragile")
                    .verified(true),
            )
            .unwrap()
            .doc
            .unwrap();
        path = hub
            .workspace()
            .join("knowledge")
            .join(format!("{}.json", util::hashed_stem(&doc.doc_id, "doc")));
        hub.close().unwrap();
    }
    let damaged = b"{not valid knowledge json".to_vec();
    fs::write(&path, &damaged).unwrap();

    let mut hub = MemoryHub::open(dir.path()).unwrap();
    assert!(hub.get_knowledge("fragile").is_none());
    let report = hub.doctor().unwrap();
    assert!(!report.healthy);
    assert!(report.issues.iter().any(|issue| issue.layer == "knowledge"));

    let error = hub
        .remember(
            RememberRequest::new("试图覆盖损坏文件", "lore")
                .doc_id("fragile")
                .verified(true)
                .confirm(true),
        )
        .unwrap_err();
    assert!(matches!(error, MemoryError::Corrupt(_)), "{error:?}");
    assert_eq!(
        fs::read(&path).unwrap(),
        damaged,
        "拒绝覆盖时损坏文件必须原样保留供取证"
    );
    assert!(hub.list_knowledge(None).is_empty());

    // 一个损坏文件不应阻塞其它新知识。
    let healthy = hub
        .remember(RememberRequest::new("不相关的新知识", "lore").doc_id("healthy"))
        .unwrap();
    assert_eq!(healthy.status, RememberStatus::Created);
    assert!(hub.get_knowledge("healthy").is_some());

    // 显式 clear_all 才清掉损坏文件并解除写保护；随后同 ID 可以重新建立正常文档。
    let removed = hub.clear_all().unwrap();
    assert!(removed >= 2, "应计入损坏文件与正常知识文件");
    assert!(!path.exists());
    let rebuilt = hub
        .remember(RememberRequest::new("重建后的正常知识点", "lore").doc_id("fragile"))
        .unwrap();
    assert_eq!(rebuilt.status, RememberStatus::Created);
    assert_eq!(
        hub.get_knowledge("fragile").unwrap().text,
        "重建后的正常知识点"
    );
    assert!(hub.doctor().unwrap().healthy);
}
