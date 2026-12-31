//! Incremental, resumable catalogue sync. Telegram message IDs are the server
//! ordering for each account; absence from a page is never treated as deletion.
use crate::{
    catalog::Catalog,
    core::{
        category_for, normalize_vault_path, validate_file_name, validate_recovery_manifest, Core,
        PrivateManifestMetadata, WorkDirectoryGuard,
    },
    error::{AppError, AppResult},
    models::VaultManifest,
    security::MasterKeyStore,
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::{fs, sync::Arc};
use tokio::time::{timeout, Duration};
use zeroize::Zeroize;

#[cfg(debug_assertions)]
pub(crate) async fn empty_recycle_bin(
    data_dir: &std::path::Path,
    expected_trash: usize,
    expected_keep: usize,
) -> AppResult<()> {
    let core = Core::new(data_dir)?;
    let result = async {
        core.ensure_unlocked()?;
        let snapshot = || -> AppResult<(Vec<String>, Vec<String>)> {
            let dashboard = core.catalog.dashboard(false, false)?;
            let (mut trash, mut keep) = (Vec::new(), Vec::new());
            for file in dashboard.files {
                if file.status == "trashed" { trash.push(file.id); } else { keep.push(file.id); }
            }
            trash.sort_unstable();
            keep.sort_unstable();
            Ok((trash, keep))
        };
        let (trash, keep) = snapshot()?;
        if trash.len() != expected_trash || keep.len() != expected_keep {
            return Err(AppError::Message("Vault contents changed. Confirm the new counts before deleting.".into()));
        }
        for account in core.catalog.dashboard(false, false)?.accounts {
            core.sync_account(&account.id).await?;
            core.require_current_sync_for_deletion(&account.id)?;
        }
        if snapshot()? != (trash.clone(), keep.clone()) {
            return Err(AppError::Message("Sync changed the vault contents. Review the Recycle Bin before deleting.".into()));
        }
        println!("Verified {} Recycle Bin items and {} retained files. Deleting from Telegram.", trash.len(), keep.len());
        let deleted = core.permanently_delete_many(&trash).await?;
        if snapshot()? != (Vec::new(), keep) {
            return Err(AppError::Message("The final catalogue did not match the expected result.".into()));
        }
        println!("Telegram deletion confirmed for {deleted} Recycle Bin items. {expected_keep} files retained.");
        Ok(())
    }.await;
    core.shutdown();
    result
}

#[cfg(debug_assertions)]
pub(crate) async fn drain_sync(data_dir: &std::path::Path) -> AppResult<()> {
    let core = Core::new(data_dir)?;
    let result = async {
        core.ensure_unlocked()?;
        let accounts = core.catalog.dashboard(false, false)?.accounts;
        if accounts.is_empty() || accounts.iter().any(|account| !account.connected) {
            return Err(AppError::Message(
                "Connect the Telegram account before draining sync".into(),
            ));
        }
        for account in accounts {
            let mut unchanged = 0;
            let mut previous = None;
            loop {
                let status = core.sync_account(&account.id).await?;
                println!(
                    "{} · {} queued · {} messages scanned",
                    status.message, status.pending, status.scanned_messages
                );
                if status.message == "Up to date"
                    && status.pending == 0
                    && status.initial_scan_complete
                {
                    break;
                }
                if previous == Some(status.pending) {
                    unchanged += 1;
                } else {
                    unchanged = 0;
                    previous = Some(status.pending);
                }
                if unchanged >= 4 || status.message.to_ascii_lowercase().contains("flood") {
                    return Err(AppError::Message(format!(
                        "Sync paused with {} queued: {}",
                        status.pending, status.message
                    )));
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }
        Ok(())
    }
    .await;
    core.shutdown();
    result
}

/// Maintenance entry point. Run with every other local TiVault instance closed.
#[cfg(debug_assertions)]
pub(crate) async fn clean_sync_duplicates(data_dir: &std::path::Path) -> AppResult<()> {
    let core = Core::new(data_dir)?;
    let result = async {
        core.ensure_unlocked()?;
        let accounts = core.catalog.dashboard(false, false)?.accounts;
        for account in accounts.into_iter().filter(|a| a.connected) {
            let key = core.sync_key(&account.id)?;
            let mut from = 0;
            let mut retained = std::collections::HashSet::new();
            let mut deletion_count = 0;
            let mut checked = 0;
            let mut remove = Vec::new();
            loop {
                let (mut ids, oldest, _, empty, _) =
                    core.telegram.sync_history_page(&account.id, from).await?;
                if empty || (from != 0 && oldest >= from) {
                    break;
                }
                ids.sort_unstable_by(|a, b| b.cmp(a));
                for id in ids {
                    let read = timeout(
                        Duration::from_secs(10),
                        core.read_sync_document(&account.id, id),
                    )
                    .await;
                    let Ok(Ok(bytes)) = read else {
                        continue;
                    };
                    let Ok(doc) = serde_json::from_slice::<Envelope>(&bytes) else {
                        continue;
                    };
                    if doc.format != "tivault-sync-v1" {
                        continue;
                    }
                    let (key_scope, mut plain) = if let Ok(plain) =
                        key.open_metadata(&doc.sealed, &doc.nonce)
                    {
                        (true, plain)
                    } else if let Ok(plain) = core.master.open_metadata(&doc.sealed, &doc.nonce) {
                        (false, plain)
                    } else {
                        continue;
                    };
                    let event = serde_json::from_slice::<SyncEvent>(&plain);
                    plain.zeroize();
                    let Ok(event) = event else {
                        continue;
                    };
                    // A separate copy of a key check may use a different
                    // encryption key and be needed for linking devices.
                    if matches!(event, SyncEvent::KeyCheck { .. }) {
                        continue;
                    }
                    use sha2::{Digest, Sha256};
                    let digest = Sha256::digest(serde_json::to_vec(&event)?);
                    checked += 1;
                    if !retained.insert((key_scope, digest)) {
                        remove.push(id);
                    }
                }
                eprintln!(
                    "Checked {checked} sync records, found {} duplicates",
                    remove.len()
                );
                from = oldest;
            }
            for batch in remove.chunks(100) {
                core.telegram.delete_messages(&account.id, batch).await?;
                deletion_count += batch.len();
                eprintln!(
                    "Deleted {deletion_count} of {} confirmed duplicates",
                    remove.len()
                );
            }
            println!(
                "Finished. Checked {checked} sync records and deleted {deletion_count} duplicates."
            );
        }
        Ok(())
    }
    .await;
    core.shutdown();
    result
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatus {
    pub account_id: String,
    pub running: bool,
    pub initial_scan_complete: bool,
    pub scanned_messages: u64,
    pub pending: u64,
    pub last_synced_at: Option<String>,
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AccountCredentials, ChunkRecord};

    fn account(c: &Catalog, id: &str) {
        c.insert_account(&AccountCredentials {
            id: id.into(),
            name: "Test".into(),
            phone: "+440000000000".into(),
            api_id: 1,
            api_hash: "test".into(),
            session_path: "/tmp/tivault-test".into(),
        })
        .unwrap();
    }
    fn fixture() -> (tempfile::TempDir, Catalog, VaultManifest) {
        let temp = tempfile::tempdir().unwrap();
        let c = Catalog::new(temp.path().join("catalog.sqlite")).unwrap();
        account(&c, "a");
        let m = VaultManifest {
            format: "televault-manifest-v2".into(),
            file_id: uuid::Uuid::new_v4().to_string(),
            name: "test.txt".into(),
            folder_path: Some("Projects".into()),
            original_size: 5,
            mime_type: "text/plain".into(),
            category: "documents".into(),
            encrypted: false,
            original_sha256: "a".repeat(64),
            wrapped_key: None,
            key_nonce: None,
            private_metadata: None,
            metadata_nonce: None,
            chunks: vec![ChunkRecord {
                index: 0,
                message_id: 1,
                size: 5,
                sha256: "b".repeat(64),
            }],
            created_at: chrono::Utc::now().to_rfc3339(),
        };
        (temp, c, m)
    }

    #[test]
    fn manifest_sync_imports_renames_moves_and_ignores_older_versions() {
        let (_temp, c, mut m) = fixture();
        c.apply_sync_manifest("a", 10, &m, None).unwrap();
        let old = m.clone();
        m.name = "renamed.txt".into();
        m.folder_path = Some("Elsewhere/Nested".into());
        c.apply_sync_manifest("a", 20, &m, None).unwrap();
        c.apply_sync_manifest("a", 10, &old, None).unwrap();
        c.apply_sync_manifest("a", 20, &m, None).unwrap();
        let file = c.file_context(&m.file_id).unwrap();
        assert_eq!(file.name, "renamed.txt");
        assert_eq!(file.folder_path, "Elsewhere/Nested");
        assert_eq!(c.dashboard(false, false).unwrap().files.len(), 1);
        assert_eq!(c.chunks(&m.file_id).unwrap().len(), 1);
    }

    #[test]
    fn field_events_before_manifest_and_out_of_order_are_preserved() {
        let (_temp, c, m) = fixture();
        c.apply_sync_event(
            "a",
            30,
            &SyncEvent::Favorite {
                id: m.file_id.clone(),
                value: true,
            },
        )
        .unwrap();
        c.apply_sync_event(
            "a",
            25,
            &SyncEvent::Favorite {
                id: m.file_id.clone(),
                value: false,
            },
        )
        .unwrap();
        c.apply_sync_event(
            "a",
            31,
            &SyncEvent::Tags {
                id: m.file_id.clone(),
                values: vec!["work".into()],
            },
        )
        .unwrap();
        c.apply_sync_manifest("a", 10, &m, None).unwrap();
        let f = c.dashboard(false, false).unwrap().files.remove(0);
        assert!(f.favorite);
        assert_eq!(f.tags, vec!["work"]);
    }

    #[test]
    fn delete_tombstones_block_late_manifests_and_manual_recovery() {
        let (_temp, c, m) = fixture();
        c.apply_sync_event(
            "a",
            30,
            &SyncEvent::Delete {
                id: m.file_id.clone(),
            },
        )
        .unwrap();
        c.apply_sync_manifest("a", 10, &m, None).unwrap();
        c.apply_sync_manifest("a", 40, &m, None).unwrap();
        assert!(c.file_context(&m.file_id).is_err());
        assert!(c
            .recover_manifest("a", 10, &m, &m.name, "Projects", &m.mime_type, &m.category)
            .is_err());
    }

    #[test]
    fn sync_cannot_replace_other_accounts_or_immutable_content() {
        let (_temp, c, mut m) = fixture();
        account(&c, "b");
        c.apply_sync_manifest("a", 10, &m, None).unwrap();
        assert!(c.apply_sync_manifest("b", 20, &m, None).is_err());
        c.apply_sync_event(
            "b",
            30,
            &SyncEvent::Delete {
                id: m.file_id.clone(),
            },
        )
        .unwrap();
        assert!(c.file_context(&m.file_id).is_ok());
        m.chunks[0].message_id = 999;
        assert!(c.apply_sync_manifest("a", 20, &m, None).is_err());
        m.original_sha256 = "c".repeat(64);
        assert!(c.apply_sync_manifest("a", 21, &m, None).is_err());
    }

    #[test]
    fn recycle_bin_and_folder_deletion_survive_reverse_history_order() {
        let (_temp, c, m) = fixture();
        c.apply_sync_manifest("a", 10, &m, None).unwrap();
        c.set_cached(&m.file_id, "/tmp/tivault-cached-test")
            .unwrap();
        let date = chrono::Utc::now().to_rfc3339();
        c.apply_sync_event(
            "a",
            30,
            &SyncEvent::Trash {
                id: m.file_id.clone(),
                deleted_at: Some(date.clone()),
                purge_at: Some(date),
            },
        )
        .unwrap();
        c.apply_sync_event(
            "a",
            31,
            &SyncEvent::Folder {
                path: "Projects".into(),
                deleted: true,
            },
        )
        .unwrap();
        assert_eq!(c.file_context(&m.file_id).unwrap().status, "trashed");
        assert!(c.cached_path(&m.file_id).unwrap().is_none());
        assert!(!c.vault_folder_exists("Projects").unwrap());
        c.apply_sync_event(
            "a",
            40,
            &SyncEvent::Trash {
                id: m.file_id.clone(),
                deleted_at: None,
                purge_at: None,
            },
        )
        .unwrap();
        assert_eq!(c.file_context(&m.file_id).unwrap().status, "ready");
    }

    #[test]
    fn bootstrap_is_once_and_account_removal_erases_linked_key_and_outbox() {
        let (_temp, c, m) = fixture();
        c.apply_sync_manifest("a", 10, &m, None).unwrap();
        c.set_favorite(&m.file_id, true).unwrap();
        c.bootstrap_sync("a").unwrap();
        let count = || {
            c.connection()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap()
        };
        let n = count();
        assert!(n >= 2);
        let key_checks: i64 = c
            .connection()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM sync_outbox WHERE payload LIKE '%key_check%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(key_checks, 1);
        c.bootstrap_sync("a").unwrap();
        assert_eq!(n, count());
        c.set_setting("sync-key:a", "sealed").unwrap();
        c.remove_account_local("a").unwrap();
        assert_eq!(count(), 0);
        assert!(c.setting("sync-key:a").unwrap().is_none());
    }

    #[test]
    fn pending_failures_rotate_instead_of_starving_older_documents() {
        let (_temp, c, _) = fixture();
        let db = c.connection().unwrap();
        db.execute(
            "INSERT INTO sync_pending(account_id,message_id) VALUES('a',10),('a',20)",
            [],
        )
        .unwrap();
        db.execute("UPDATE sync_pending SET attempts=1 WHERE message_id=20", [])
            .unwrap();
        let next: i64 = db
            .query_row(
                "SELECT message_id FROM sync_pending ORDER BY attempts,message_id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(next, 10);
    }

    #[test]
    fn linked_key_can_rewrap_for_an_independent_device_without_changing_original() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let original = MasterKeyStore::load_or_create_for_test(a.path()).unwrap();
        let second = MasterKeyStore::load_or_create_for_test(b.path()).unwrap();
        let linked = MasterKeyStore::from_recovery(&original.export_recovery()).unwrap();
        let (w, n) = original.wrap_file_key(&[42; 32]).unwrap();
        assert!(second.unwrap_file_key(&w, &n).is_err());
        let mut plain = linked.unwrap_file_key(&w, &n).unwrap();
        let (local, nonce) = second.wrap_file_key(&plain).unwrap();
        plain.zeroize();
        assert_eq!(second.unwrap_file_key(&local, &nonce).unwrap(), [42; 32]);
        let (remote, nonce) = linked.wrap_file_key(&[43; 32]).unwrap();
        assert_eq!(original.unwrap_file_key(&remote, &nonce).unwrap(), [43; 32]);
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Cursor {
    #[serde(default)]
    initialized: bool,
    head: i64,
    from: i64,
    next_head: i64,
    scanned: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum SyncEvent {
    KeyCheck {
        nonce: String,
    },
    Favorite {
        id: String,
        value: bool,
    },
    Tags {
        id: String,
        values: Vec<String>,
    },
    Trash {
        id: String,
        deleted_at: Option<String>,
        purge_at: Option<String>,
    },
    Delete {
        id: String,
    },
    Folder {
        path: String,
        deleted: bool,
    },
}

impl SyncEvent {
    fn entity(&self) -> String {
        match self {
            Self::KeyCheck { .. } => "key-check".into(),
            Self::Favorite { id, .. } => format!("favorite:{id}"),
            Self::Tags { id, .. } => format!("tags:{id}"),
            Self::Trash { id, .. } => format!("trash:{id}"),
            Self::Delete { id } => format!("delete:{id}"),
            Self::Folder { path, .. } => format!("folder:{path}"),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    format: String,
    sealed: String,
    nonce: String,
}

// Old documents contain a single event. Keep reading those so existing
// catalogues and deletion history remain recoverable.
#[derive(Deserialize)]
#[serde(untagged)]
enum EventDocument {
    Single(SyncEvent),
    Batch(Vec<SyncEvent>),
}

impl Catalog {
    fn bootstrap_sync(&self, account: &str) -> AppResult<()> {
        let marker = format!("sync-bootstrap:{account}");
        if self.setting(&marker)?.is_some() {
            return Ok(());
        }
        let d = self.dashboard(false, false)?;
        let c = self.connection()?;
        let tx = c.unchecked_transaction()?;
        let mut events = Vec::new();
        let local_files = d
            .files
            .iter()
            .filter(|f| f.account_id == account && f.status != "uploading")
            .collect::<Vec<_>>();
        if !local_files.is_empty() {
            events.push(SyncEvent::KeyCheck {
                nonce: uuid::Uuid::new_v4().to_string(),
            });
        }
        for file in local_files {
            if file.favorite {
                events.push(SyncEvent::Favorite {
                    id: file.id.clone(),
                    value: true,
                });
            }
            if !file.tags.is_empty() {
                events.push(SyncEvent::Tags {
                    id: file.id.clone(),
                    values: file.tags.clone(),
                });
            }
            if file.status == "trashed" {
                events.push(SyncEvent::Trash {
                    id: file.id.clone(),
                    deleted_at: file.deleted_at.clone(),
                    purge_at: file.purge_at.clone(),
                });
            }
        }
        // Empty folders have no file manifest, so need their own sync record.
        for folder in d.folders {
            events.push(SyncEvent::Folder {
                path: folder.path,
                deleted: false,
            });
        }
        for event in events {
            tx.execute(
                "INSERT INTO sync_outbox(account_id,payload) VALUES(?1,?2)",
                params![account, serde_json::to_string(&event)?],
            )?;
        }
        tx.execute(
            "INSERT OR IGNORE INTO settings(key,value) VALUES(?1,'1')",
            [marker],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub(crate) fn record_sync_event(
        &self,
        account: &str,
        revision: i64,
        event: &SyncEvent,
    ) -> AppResult<()> {
        let c = self.connection()?;
        let tx = c.unchecked_transaction()?;
        tx.execute("INSERT INTO sync_versions(account_id,entity,revision) VALUES(?1,?2,?3) ON CONFLICT(account_id,entity) DO UPDATE SET revision=MAX(revision,excluded.revision)",params![account,event.entity(),revision])?;
        tx.execute("INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![format!("sync-event:{account}:{}",event.entity()),serde_json::to_string(&(revision,event))?])?;
        tx.execute(
            "INSERT OR IGNORE INTO sync_seen VALUES(?1,?2)",
            params![account, revision],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub(crate) fn enqueue_sync(&self, account: &str, event: &SyncEvent) -> AppResult<()> {
        self.connection()?.execute(
            "INSERT INTO sync_outbox(account_id,payload) VALUES(?1,?2)",
            params![account, serde_json::to_string(event)?],
        )?;
        Ok(())
    }

    fn apply_sync_event(&self, account: &str, revision: i64, event: &SyncEvent) -> AppResult<()> {
        let mut c = self.connection()?;
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let entity = event.entity();
        let current: i64 = tx
            .query_row(
                "SELECT revision FROM sync_versions WHERE account_id=?1 AND entity=?2",
                params![account, entity],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        if current > revision {
            return Ok(());
        }
        match event {
            SyncEvent::KeyCheck { nonce } => {
                if uuid::Uuid::parse_str(nonce).is_err() {
                    return Err(AppError::Message("Invalid sync key check".into()));
                }
            }
            SyncEvent::Folder { path, deleted } => {
                let path = normalize_vault_path(path)?;
                if path.is_empty() {
                    return Err(AppError::Message("Invalid sync folder".into()));
                }
                // Exact paths only: a concurrent newly-created child must survive.
                if *deleted {
                    tx.execute("DELETE FROM vault_folders WHERE path=?1", [&path])?;
                } else {
                    tx.execute(
                        "INSERT OR IGNORE INTO vault_folders(id,path,created_at) VALUES(?1,?2,?3)",
                        params![
                            uuid::Uuid::new_v4().to_string(),
                            path,
                            chrono::Utc::now().to_rfc3339()
                        ],
                    )?;
                }
            }
            SyncEvent::Delete { id } => {
                let active: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM transfers t JOIN vault_files f ON f.id=t.file_id WHERE f.id=?1 AND f.account_id=?2 AND t.state NOT IN ('complete','failed'))", params![id,account], |r| r.get(0))?;
                if active {
                    return Err(AppError::Message(
                        "Remote deletion is waiting for this device's active transfer".into(),
                    ));
                }
                tx.execute(
                    "DELETE FROM vault_files WHERE id=?1 AND account_id=?2",
                    params![id, account],
                )?;
            }
            SyncEvent::Favorite { id, value } => {
                tx.execute(
                    "UPDATE vault_files SET favorite=?3 WHERE id=?1 AND account_id=?2",
                    params![id, account, *value as i64],
                )?;
            }
            SyncEvent::Tags { id, values } => {
                if values.len() > 50 || values.iter().any(|v| v.len() > 100) {
                    return Err(AppError::Message("Invalid synced tags".into()));
                }
                tx.execute(
                    "UPDATE vault_files SET tags_json=?3 WHERE id=?1 AND account_id=?2",
                    params![id, account, serde_json::to_string(values)?],
                )?;
            }
            SyncEvent::Trash {
                id,
                deleted_at,
                purge_at,
            } => {
                if deleted_at.is_some() != purge_at.is_some()
                    || deleted_at
                        .iter()
                        .chain(purge_at.iter())
                        .any(|v| chrono::DateTime::parse_from_rfc3339(v).is_err())
                {
                    return Err(AppError::Message("Invalid recycle-bin dates".into()));
                }
                tx.execute("UPDATE vault_files SET status=?3,deleted_at=?4,purge_at=?5,cached=CASE WHEN ?4 IS NULL THEN cached ELSE 0 END,cache_path=CASE WHEN ?4 IS NULL THEN cache_path ELSE NULL END WHERE id=?1 AND account_id=?2 AND status!='uploading'", params![id,account,if deleted_at.is_some(){"trashed"}else{"ready"},deleted_at,purge_at])?;
            }
        }
        tx.execute("INSERT INTO sync_versions(account_id,entity,revision) VALUES(?1,?2,?3) ON CONFLICT(account_id,entity) DO UPDATE SET revision=excluded.revision", params![account,entity,revision])?;
        // Keep the latest field event for manifests that arrive on a later page.
        tx.execute("INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![format!("sync-event:{account}:{entity}"),serde_json::to_string(&(revision,event))?])?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn apply_sync_manifest(
        &self,
        account: &str,
        revision: i64,
        m: &VaultManifest,
        private: Option<&PrivateManifestMetadata>,
    ) -> AppResult<()> {
        let name = validate_file_name(private.map(|p| p.name.as_str()).unwrap_or(&m.name))?;
        let folder = normalize_vault_path(
            private
                .map(|p| p.folder_path.as_str())
                .or(m.folder_path.as_deref())
                .unwrap_or(""),
        )?;
        let mime = private
            .map(|p| p.mime_type.as_str())
            .unwrap_or(&m.mime_type);
        let mut c = self.connection()?;
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let deleted: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_versions WHERE account_id=?1 AND entity=?2)",
            params![account, format!("delete:{}", m.file_id)],
            |r| r.get(0),
        )?;
        if deleted {
            return Ok(());
        }
        let existing: Option<(String, i64, Option<String>, String)> = tx.query_row("SELECT account_id,COALESCE(manifest_message_id,0),original_sha256,status FROM vault_files WHERE id=?1", [&m.file_id], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
        if let Some((owner, old, hash, state)) = existing {
            if owner != account {
                return Err(AppError::Message(
                    "Sync file belongs to a different account".into(),
                ));
            }
            if old >= revision {
                return Ok(());
            }
            if matches!(state.as_str(), "uploading" | "cancelled") {
                return Err(AppError::Message(
                    "Sync is waiting for a local upload or cancellation to finish".into(),
                ));
            }
            if hash.as_deref() != Some(m.original_sha256.as_str()) {
                return Err(AppError::Message(
                    "Conflicting immutable file content; sync did not overwrite it".into(),
                ));
            }
            let previous = self.chunks(&m.file_id)?;
            if serde_json::to_value(&previous)? != serde_json::to_value(&m.chunks)? {
                return Err(AppError::Message(
                    "Conflicting chunk map; sync did not overwrite it".into(),
                ));
            }
            tx.execute("UPDATE vault_files SET name=?2,folder_path=?3,mime_type=?4,category=?5,manifest_message_id=?6,wrapped_key=?7,key_nonce=?8,status=CASE WHEN status='missing' THEN 'ready' ELSE status END WHERE id=?1", params![m.file_id,name,folder,mime,category_for(&name),revision,m.wrapped_key,m.key_nonce])?;
        } else {
            tx.execute("INSERT INTO vault_files(id,name,folder_path,category,size,mime_type,encrypted,cached,chunk_count,account_id,created_at,status,original_sha256,wrapped_key,key_nonce,manifest_message_id) VALUES(?1,?2,?3,?4,?5,?6,?7,0,?8,?9,?10,'ready',?11,?12,?13,?14)", params![m.file_id,name,folder,category_for(&name),m.original_size as i64,mime,m.encrypted as i64,m.chunks.len() as i64,account,m.created_at,m.original_sha256,m.wrapped_key,m.key_nonce,revision])?;
            for chunk in &m.chunks {
                tx.execute("INSERT INTO chunks(file_id,chunk_index,message_id,size,sha256) VALUES(?1,?2,?3,?4,?5)", params![m.file_id,chunk.index,chunk.message_id,chunk.size as i64,chunk.sha256])?;
            }
        }
        tx.commit()?;
        // An older manifest must not recreate a folder deleted on a later page.
        let folder_deleted = self
            .setting(&format!("sync-event:{account}:folder:{folder}"))?
            .and_then(|raw| serde_json::from_str::<(i64, SyncEvent)>(&raw).ok())
            .is_some_and(|(r, e)| {
                r > revision && matches!(e, SyncEvent::Folder { deleted: true, .. })
            });
        if !folder_deleted {
            self.ensure_vault_folder_path(&folder)?;
        }
        for prefix in ["favorite", "tags", "trash"] {
            if let Some(raw) =
                self.setting(&format!("sync-event:{account}:{prefix}:{}", m.file_id))?
            {
                let (revision, event): (i64, SyncEvent) = serde_json::from_str(&raw)?;
                self.apply_sync_event(account, revision, &event)?;
            }
        }
        Ok(())
    }
}

impl Core {
    pub(crate) fn require_current_sync_for_deletion(&self, account: &str) -> AppResult<()> {
        let status = self
            .catalog
            .setting(&format!("sync-status:{account}"))?
            .and_then(|raw| serde_json::from_str::<SyncStatus>(&raw).ok());
        if status.is_some_and(|s| s.initial_scan_complete && s.message == "Up to date")
            && self.sync_pending_count(account)? == 0
        {
            return Ok(());
        }
        Err(AppError::Message(
            "Finish syncing this account in Storage & sync before permanently deleting files."
                .into(),
        ))
    }

    pub(crate) fn sync_key(&self, account: &str) -> AppResult<MasterKeyStore> {
        if let Some(raw) = self.catalog.setting(&format!("sync-key:{account}"))? {
            let (sealed, nonce): (String, String) = serde_json::from_str(&raw)?;
            let mut bytes = self.master.open_metadata(&sealed, &nonce)?;
            let result = std::str::from_utf8(&bytes)
                .map_err(|_| AppError::Crypto("Invalid linked key".into()))
                .and_then(MasterKeyStore::from_recovery);
            bytes.zeroize();
            result
        } else {
            Ok(self.master.clone())
        }
    }

    pub async fn link_sync_key(&self, account: &str, mut recovery_key: String) -> AppResult<()> {
        self.ensure_unlocked()?;
        let _gate = self.sync_gate.lock().await;
        self.catalog.account_credentials(account)?;
        let candidate = MasterKeyStore::from_recovery(&recovery_key);
        let result = self.master.seal_metadata(recovery_key.trim().as_bytes());
        recovery_key.zeroize();
        let candidate = candidate?;
        // Verify against authenticated Telegram metadata before changing the key
        // used for future uploads. A syntactically valid wrong key is not enough.
        let ids = self.catalog.connection()?.prepare("SELECT message_id FROM (SELECT message_id FROM sync_pending WHERE account_id=?1 UNION SELECT manifest_message_id AS message_id FROM vault_files WHERE account_id=?1 AND encrypted=1 AND manifest_message_id IS NOT NULL) ORDER BY message_id DESC LIMIT 50")?
            .query_map([account], |r| r.get::<_, i64>(0))?.collect::<Result<Vec<_>, _>>()?;
        let verified = timeout(Duration::from_secs(60), async {
            for id in ids {
                if let Ok(bytes) = self.read_sync_document(account, id).await {
                    if let Ok(e) = serde_json::from_slice::<Envelope>(&bytes) {
                        if let Ok(mut plain) = candidate.open_metadata(&e.sealed, &e.nonce) {
                            plain.zeroize();
                            return true;
                        }
                    } else if let Ok(m) = serde_json::from_slice::<VaultManifest>(&bytes) {
                        if let (Some(w), Some(n)) = (m.wrapped_key, m.key_nonce) {
                            if let Ok(mut key) = candidate.unwrap_file_key(&w, &n) {
                                key.zeroize();
                                return true;
                            }
                        }
                    }
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        if !verified {
            return Err(AppError::Crypto("Could not verify this recovery key against this account's Telegram metadata. Run Sync now first, then use the key from the original device. Your existing key has not changed.".into()));
        }
        self.catalog.set_setting(
            &format!("sync-key:{account}"),
            serde_json::to_string(&result?)?,
        )?;
        Ok(())
    }

    pub fn export_account_sync_key(&self, account: &str) -> AppResult<String> {
        self.ensure_unlocked()?;
        self.catalog.account_credentials(account)?;
        Ok(self.sync_key(account)?.export_recovery())
    }

    pub fn sync_statuses(&self) -> AppResult<Vec<SyncStatus>> {
        self.ensure_unlocked()?;
        let dashboard = self
            .catalog
            .dashboard(self.master.is_ready(), self.master.keychain_backed())?;
        let live = self.sync_status.lock().unwrap();
        Ok(dashboard
            .accounts
            .iter()
            .map(|a| {
                live.get(&a.id).cloned().unwrap_or_else(|| {
                    self.catalog
                        .setting(&format!("sync-status:{}", a.id))
                        .ok()
                        .flatten()
                        .and_then(|s| serde_json::from_str::<SyncStatus>(&s).ok())
                        .map(|mut s| {
                            s.running = false;
                            s
                        })
                        .unwrap_or(SyncStatus {
                            account_id: a.id.clone(),
                            message: if a.connected {
                                "Waiting to sync"
                            } else {
                                "Account disconnected"
                            }
                            .into(),
                            ..Default::default()
                        })
                })
            })
            .collect())
    }

    pub async fn sync_account(&self, account: &str) -> AppResult<SyncStatus> {
        self.ensure_unlocked()?;
        let _gate = self.sync_gate.try_lock().map_err(|_| {
            AppError::Message(
                "A sync is already running; progress continues in the background".into(),
            )
        })?;
        self.catalog.account_credentials(account)?;
        let mut status = SyncStatus {
            account_id: account.into(),
            running: true,
            message: "Syncing Saved Messages…".into(),
            ..Default::default()
        };
        status.last_synced_at = self
            .catalog
            .setting(&format!("sync-status:{account}"))?
            .and_then(|s| serde_json::from_str::<SyncStatus>(&s).ok())
            .and_then(|s| s.last_synced_at);
        self.sync_status
            .lock()
            .unwrap()
            .insert(account.into(), status.clone());
        let result = self.sync_pass(account, &mut status).await;
        status.running = false;
        match result {
            Ok(()) => {
                if status.message == "Up to date" {
                    status.last_synced_at = Some(chrono::Utc::now().to_rfc3339());
                    status.message = "Up to date".into();
                }
            }
            Err(e) => status.message = e.to_string(),
        }
        self.catalog.set_setting(
            &format!("sync-status:{account}"),
            serde_json::to_string(&status)?,
        )?;
        self.sync_status
            .lock()
            .unwrap()
            .insert(account.into(), status.clone());
        Ok(status)
    }

    async fn sync_pass(&self, account: &str, status: &mut SyncStatus) -> AppResult<()> {
        self.catalog.bootstrap_sync(account)?;
        // Receive first. Never drop an in-flight send just to meet the
        // scan deadline, since Telegram may still deliver the document.
        let received = self.scan_sync_history(account, status, None).await;
        let outgoing = self.flush_sync_outbox(account).await;
        status.pending = self.sync_pending_count(account)?;
        received?;
        outgoing?;
        if status.pending != 0 && status.message == "Up to date" {
            status.message = format!("{} changes waiting to sync", status.pending);
        }
        Ok(())
    }

    fn sync_pending_count(&self, account: &str) -> AppResult<u64> {
        Ok(self.catalog.connection()?.query_row(
            "SELECT (SELECT COUNT(*) FROM sync_pending WHERE account_id=?1)+(SELECT COUNT(*) FROM sync_outbox WHERE account_id=?1)",
            [account], |row| row.get::<_, u64>(0),
        )?)
    }

    async fn flush_sync_outbox(&self, account: &str) -> AppResult<()> {
        let c = self.catalog.connection()?;
        let outgoing = c
            .prepare("SELECT id,payload FROM sync_outbox WHERE account_id=?1 ORDER BY id")?
            .query_map([account], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if outgoing.is_empty() {
            return Ok(());
        }
        self.ensure_unlocked()?;
        let mut latest = std::collections::HashMap::new();
        for (id, payload) in &outgoing {
            let event: SyncEvent = serde_json::from_str(payload)?;
            latest.insert(event.entity(), (*id, event));
        }
        let mut latest: Vec<_> = latest.into_values().collect();
        latest.sort_unstable_by_key(|(id, _)| *id);
        let mut entities = std::collections::HashSet::new();
        let mut events = Vec::new();
        let mut payload_bytes = 0;
        for (_, event) in latest.into_iter().take(500) {
            payload_bytes += serde_json::to_vec(&event)?.len() + 1;
            if payload_bytes > 1024 * 1024 {
                break;
            }
            entities.insert(event.entity());
            events.push(event);
        }
        if events.is_empty() {
            return Err(AppError::Message(
                "An outgoing sync change exceeds the document size limit".into(),
            ));
        }
        let bytes = if let [event] = events.as_slice() {
            serde_json::to_vec(event)?
        } else {
            serde_json::to_vec(&events)?
        };
        let revision = self.publish_sync_payload(account, &bytes).await?;
        // Save the received message and acknowledge the outbox together.
        // Local changes are already applied. Import the document through
        // the usual pending queue if any of its events need reconciliation.
        let tx = c.unchecked_transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO sync_pending(account_id,message_id) VALUES(?1,?2)",
            params![account, revision],
        )?;
        for (id, payload) in outgoing {
            let event: SyncEvent = serde_json::from_str(&payload)?;
            if entities.contains(&event.entity()) {
                tx.execute("DELETE FROM sync_outbox WHERE id=?1", [id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    async fn scan_sync_history(
        &self,
        account: &str,
        status: &mut SyncStatus,
        mut warning: Option<String>,
    ) -> AppResult<()> {
        let scan_deadline = tokio::time::Instant::now() + Duration::from_secs(25);
        let key = format!("sync-cursor:{account}");
        let mut cursor: Cursor = self
            .catalog
            .setting(&key)?
            .map(|s| serde_json::from_str(&s))
            .transpose()?
            .unwrap_or_default();
        for _ in 0..10 {
            self.ensure_unlocked()?;
            let (ids, oldest, newest, empty, count) = match tokio::time::timeout_at(
                scan_deadline,
                self.telegram.sync_history_page(account, cursor.from),
            )
            .await
            {
                Ok(Ok(page)) => page,
                Ok(Err(error)) => {
                    warning = Some(error.to_string());
                    break;
                }
                Err(_) => {
                    warning =
                        Some("Reading Saved Messages timed out; saved progress will resume".into());
                    break;
                }
            };
            cursor.next_head = cursor.next_head.max(newest);
            cursor.scanned += count;
            let c = self.catalog.connection()?;
            let tx = c.unchecked_transaction()?;
            for id in ids.into_iter().filter(|id| *id > cursor.head) {
                tx.execute("INSERT OR IGNORE INTO sync_pending(account_id,message_id) SELECT ?1,?2 WHERE NOT EXISTS(SELECT 1 FROM sync_seen WHERE account_id=?1 AND message_id=?2)",params![account,id])?;
            }
            let complete = empty || (cursor.head > 0 && oldest <= cursor.head);
            if complete {
                cursor.initialized = true;
                cursor.head = cursor.head.max(cursor.next_head);
                cursor.from = 0;
                cursor.next_head = 0;
            } else {
                cursor.from = oldest;
            }
            tx.execute("INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![key,serde_json::to_string(&cursor)?])?;
            tx.commit()?;
            if complete {
                break;
            }
        }
        status.scanned_messages = cursor.scanned;
        status.initial_scan_complete = cursor.initialized || cursor.head > 0;
        {
            let c = self.catalog.connection()?;
            let tx = c.unchecked_transaction()?;
            tx.execute("INSERT OR IGNORE INTO sync_seen(account_id,message_id)
                    SELECT p.account_id,p.message_id FROM sync_pending p
                    JOIN vault_files f ON f.account_id=p.account_id AND f.manifest_message_id=p.message_id
                    WHERE p.account_id=?1 AND f.status IN ('ready','trashed')", [account])?;
            tx.execute("DELETE FROM sync_pending AS p WHERE account_id=?1 AND EXISTS
                    (SELECT 1 FROM sync_seen s WHERE s.account_id=p.account_id AND s.message_id=p.message_id)", [account])?;
            tx.commit()?;
        }
        self.sync_status
            .lock()
            .unwrap()
            .insert(account.into(), status.clone());
        let ids=self.catalog.connection()?.prepare("SELECT message_id FROM sync_pending WHERE account_id=?1 ORDER BY attempts, message_id DESC LIMIT 30")?.query_map([account],|r|r.get::<_,i64>(0))?.collect::<Result<Vec<_>,_>>()?;
        let import_deadline = tokio::time::Instant::now() + Duration::from_secs(35);
        for id in ids {
            self.ensure_unlocked()?;
            let remaining = import_deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining < Duration::from_secs(2) {
                break;
            }
            self.catalog.connection()?.execute(
                "UPDATE sync_pending SET attempts=attempts+1 WHERE account_id=?1 AND message_id=?2",
                params![account, id],
            )?;
            match timeout(
                remaining.min(Duration::from_secs(20)),
                self.apply_sync_document(account, id),
            )
            .await
            {
                Ok(Ok(())) => {
                    let c = self.catalog.connection()?;
                    let tx = c.unchecked_transaction()?;
                    tx.execute(
                        "INSERT OR IGNORE INTO sync_seen VALUES(?1,?2)",
                        params![account, id],
                    )?;
                    tx.execute(
                        "DELETE FROM sync_pending WHERE account_id=?1 AND message_id=?2",
                        params![account, id],
                    )?;
                    tx.commit()?;
                }
                Ok(Err(e)) => {
                    // Old manifests can be removed by rename/move. Missing
                    // metadata is skipped, never interpreted as file deletion.
                    if matches!(&e, AppError::Telegram(message) if message.contains("Message not found") || message.contains("MESSAGE_NOT_FOUND") || message == "The Telegram message is not a document")
                    {
                        let c = self.catalog.connection()?;
                        let tx = c.unchecked_transaction()?;
                        tx.execute(
                            "INSERT OR IGNORE INTO sync_seen VALUES(?1,?2)",
                            params![account, id],
                        )?;
                        tx.execute(
                            "DELETE FROM sync_pending WHERE account_id=?1 AND message_id=?2",
                            params![account, id],
                        )?;
                        tx.commit()?;
                        continue;
                    }
                    warning = Some(e.to_string());
                }
                Err(_) => {
                    warning = Some("A sync document timed out; it will retry".into());
                    break;
                }
            }
        }
        status.pending = self.sync_pending_count(account)?;
        status.message = warning.unwrap_or_else(|| {
            if cursor.from != 0 {
                "Scanning older Saved Messages; progress is saved".into()
            } else if status.pending == 0 {
                "Up to date".into()
            } else {
                format!("{} changes waiting to sync", status.pending)
            }
        });
        Ok(())
    }

    pub(crate) async fn publish_sync_event(
        &self,
        account: &str,
        event: &SyncEvent,
    ) -> AppResult<i64> {
        self.publish_sync_payload(account, &serde_json::to_vec(event)?)
            .await
    }

    async fn publish_sync_payload(&self, account: &str, payload: &[u8]) -> AppResult<i64> {
        let (sealed, nonce) = self.sync_key(account)?.seal_metadata(payload)?;
        let envelope = Envelope {
            format: "tivault-sync-v1".into(),
            sealed,
            nonce,
        };
        let work = self
            .work_dir
            .join("sync")
            .join(uuid::Uuid::new_v4().to_string());
        let _guard = WorkDirectoryGuard::new(work.clone());
        fs::create_dir_all(&work)?;
        crate::security::set_private_directory_permissions(&work)?;
        let path = work.join("change.tvsync.json");
        fs::write(&path, serde_json::to_vec(&envelope)?)?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        self.telegram
            .upload_document(account, &path, "#TiVaultSync v1", |_, _| {
                tokio::time::Instant::now() < deadline
            })
            .await
    }

    async fn read_sync_document(&self, account: &str, id: i64) -> AppResult<Vec<u8>> {
        let size = self.telegram.document_message_size(account, id).await?;
        if size == 0 || size > 2 * 1024 * 1024 {
            return Err(AppError::Message(
                "Sync document exceeds the 2 MiB limit".into(),
            ));
        }
        let work = self
            .work_dir
            .join("sync")
            .join(uuid::Uuid::new_v4().to_string());
        let _guard = WorkDirectoryGuard::new(work.clone());
        fs::create_dir_all(&work)?;
        crate::security::set_private_directory_permissions(&work)?;
        let path = work.join("metadata.json");
        self.telegram
            .download_document(account, id, &path, |n, _| n <= 2 * 1024 * 1024)
            .await?;
        let bytes = fs::read(&path)?;
        if bytes.len() > 2 * 1024 * 1024 {
            return Err(AppError::Message("Sync metadata is too large".into()));
        }
        Ok(bytes)
    }

    async fn apply_sync_document(&self, account: &str, id: i64) -> AppResult<()> {
        let bytes = self.read_sync_document(account, id).await?;
        let linked = self.sync_key(account)?;
        if let Ok(envelope) = serde_json::from_slice::<Envelope>(&bytes) {
            if envelope.format != "tivault-sync-v1" {
                return Err(AppError::Message("Unsupported sync format".into()));
            }
            let mut decoded = linked
                .open_metadata(&envelope.sealed, &envelope.nonce)
                .or_else(|_| self.master.open_metadata(&envelope.sealed, &envelope.nonce))
                .map_err(|_| {
                    AppError::Crypto(
                        "Connect the recovery key from your other device in Storage & sync".into(),
                    )
                })?;
            let parsed = serde_json::from_slice::<EventDocument>(&decoded);
            decoded.zeroize();
            let events = match parsed? {
                EventDocument::Single(event) => vec![event],
                EventDocument::Batch(events) => events,
            };
            for event in events {
                let removed_local_data = match &event {
                    SyncEvent::Delete { id }
                    | SyncEvent::Trash {
                        id,
                        deleted_at: Some(_),
                        ..
                    } => self
                        .catalog
                        .file_context(id)
                        .ok()
                        .filter(|file| file.account_id == account)
                        .map(|_| (id.clone(), self.catalog.cached_path(id).ok().flatten())),
                    _ => None,
                };
                if let Some((file_id, _)) = &removed_local_data {
                    self.close_file_previews(file_id).await;
                }
                self.catalog.apply_sync_event(account, id, &event)?;
                if let Some((file_id, cached_path)) = removed_local_data {
                    self.cleanup_file_work(&file_id, cached_path);
                }
            }
            return Ok(());
        }
        let mut manifest: VaultManifest = serde_json::from_slice(&bytes)?;
        validate_recovery_manifest(&manifest)?;
        if manifest.private_metadata.is_some() != manifest.metadata_nonce.is_some() {
            return Err(AppError::Crypto("Incomplete private metadata".into()));
        }
        let mut private = None;
        if manifest.encrypted {
            let wrapped = manifest
                .wrapped_key
                .as_deref()
                .ok_or_else(|| AppError::Crypto("Missing file key".into()))?;
            let nonce = manifest
                .key_nonce
                .as_deref()
                .ok_or_else(|| AppError::Crypto("Missing key nonce".into()))?;
            let (source, mut file_key) = match linked.unwrap_file_key(wrapped, nonce) {
                Ok(key) => (&linked, key),
                Err(_) => (
                    &self.master,
                    self.master.unwrap_file_key(wrapped, nonce).map_err(|_| {
                        AppError::Crypto(
                            "Connect the recovery key from your other device in Storage & sync"
                                .into(),
                        )
                    })?,
                ),
            };
            if let (Some(sealed), Some(nonce)) =
                (&manifest.private_metadata, &manifest.metadata_nonce)
            {
                let mut decoded = source.open_metadata(sealed, nonce)?;
                let parsed = serde_json::from_slice::<PrivateManifestMetadata>(&decoded);
                decoded.zeroize();
                private = Some(parsed?);
            }
            let result = self.master.wrap_file_key(&file_key);
            file_key.zeroize();
            let (wrapped, nonce) = result?;
            manifest.wrapped_key = Some(wrapped);
            manifest.key_nonce = Some(nonce);
        }
        self.catalog
            .apply_sync_manifest(account, id, &manifest, private.as_ref())
    }

    pub async fn sync_loop(self: Arc<Self>) {
        loop {
            if self.ensure_unlocked().is_ok() {
                if let Ok(d) = self
                    .catalog
                    .dashboard(self.master.is_ready(), self.master.keychain_backed())
                {
                    for account in d.accounts.into_iter().filter(|a| a.connected) {
                        let _ = self.sync_account(&account.id).await;
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    }
}
