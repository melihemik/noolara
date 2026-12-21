//! Active Storage on every database.

mod support;

use noolara::record::Migrator;
use noolara::storage::{self, Storage};

#[tokio::test]
async fn blobs_are_stored_attached_and_purged() {
    let db = support::database("storage").await;
    Migrator::from_refs(&db, storage::migrations().to_vec()).migrate().await.unwrap();
    let dir = std::env::temp_dir().join(format!("noolara-storage-{}-{}", std::process::id(), db.dialect().as_str()));
    let storage = Storage::new(dir.clone());

    let first = storage.create_blob(&db, b"one", "../../etc/one.txt", "text/plain").await.unwrap();
    assert_eq!(first.filename, "one.txt");
    assert_eq!(storage.find_blob(&db, first.id).await.unwrap().key, first.key);
    assert_eq!(storage.download(&first).await.unwrap(), b"one");

    storage.attach_one(&db, "User", 7, "avatar", &first).await.unwrap();
    let second = storage.create_blob(&db, b"two!", "two.png", "image/png").await.unwrap();
    storage.attach_one(&db, "User", 7, "avatar", &second).await.unwrap();
    let attached = storage.attached(&db, "User", 7, "avatar").await.unwrap();
    assert_eq!(attached.iter().map(|b| b.id).collect::<Vec<_>>(), vec![second.id]);
    assert_eq!(attached[0].byte_size, 4);
    // Replacing the avatar purged the old one, file included.
    assert!(storage.find_blob(&db, first.id).await.is_err());
    assert!(!storage.path_for(&first.key).exists());

    storage.purge_all_for(&db, "User", 7).await.unwrap();
    assert!(storage.attached_one(&db, "User", 7, "avatar").await.unwrap().is_none());
    let _ = std::fs::remove_dir_all(dir);
}
