use crate::{
    chunker::{
        append_chunk_to_file_with_progress, prepare_upload_streaming_with_progress, sha256_file,
        PreparedChunk,
    },
    commands::AppState,
    core::Core,
    error::{AppError, AppResult},
    models::ChunkRecord,
};
use argon2::{password_hash::SaltString, Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use rand::RngCore;
use rusqlite::params;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tauri::{ipc::Channel, State};
use uuid::Uuid;
use zeroize::Zeroizing;

const LEGACY_LIMIT: u64 = 128 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct PrivateParts {
    size: u64,
    hash: String,
    wrapped_key: String,
    key_nonce: String,
    chunks: Vec<ChunkRecord>,
}

#[derive(Clone, Serialize)]
pub struct TransferProgress {
    phase: &'static str,
    bytes: u64,
    total: u64,
}

fn report(channel: &Channel<TransferProgress>, phase: &'static str, bytes: u64, total: u64) {
    let _ = channel.send(TransferProgress {
        phase,
        bytes,
        total,
    });
}
fn error(s: &str) -> AppError {
    AppError::Message(s.into())
}
fn hash(value: &str) -> AppResult<String> {
    let mut bytes = [0; 16];
    rand::rng().fill_bytes(&mut bytes);
    let salt = SaltString::encode_b64(&bytes).map_err(|_| error("Salt generation failed"))?;
    Argon2::default()
        .hash_password(value.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|_| error("Could not protect credential"))
}
fn verify(value: &str, encoded: &str) -> bool {
    PasswordHash::new(encoded).is_ok_and(|h| {
        Argon2::default()
            .verify_password(value.as_bytes(), &h)
            .is_ok()
    })
}
#[derive(Serialize, Deserialize)]
struct Credentials {
    pin: String,
    recovery: String,
}
#[derive(Serialize)]
pub struct Gate {
    configured: bool,
    token: Option<String>,
    recovery: Option<String>,
}
#[tauri::command]
pub fn personal_auth(
    state: State<'_, AppState>,
    action: String,
    pin: String,
    recovery: String,
    token: String,
) -> AppResult<Gate> {
    let core = &state.0;
    core.ensure_unlocked()?;
    let mut session = core.personal_session.lock().unwrap();
    let stored = core.catalog.setting("personal_credentials")?;
    let mut gate = Gate {
        configured: stored.is_some(),
        token: None,
        recovery: None,
    };
    match action.as_str() {
        "status" => return Ok(gate),
        "lock" => {
            if session.as_ref().is_some_and(|(s, _)| s == &token) {
                session.take();
            }
            return Ok(gate);
        }
        "setup" | "reset" | "unlock" => {}
        _ => return Err(error("Unknown Personal Vault action")),
    }
    if !(8..=16).contains(&pin.len()) || !pin.bytes().all(|c| c.is_ascii_digit()) {
        return Err(error("Enter an 8–16 digit PIN"));
    }
    let now = chrono::Utc::now().timestamp();
    let next = core
        .catalog
        .setting("personal_retry")?
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    if next > now {
        return Err(error("Please wait a few seconds before trying again"));
    }
    match (action.as_str(), stored) {
        ("setup", None) => {
            let code = Uuid::new_v4().to_string();
            let credentials = Credentials {
                pin: hash(&pin)?,
                recovery: hash(&code)?,
            };
            core.catalog
                .set_setting("personal_credentials", serde_json::to_string(&credentials)?)?;
            gate.recovery = Some(code);
        }
        (operation @ ("unlock" | "reset"), Some(raw)) => {
            let mut credentials: Credentials = serde_json::from_str(&raw)?;
            let valid = if operation == "reset" {
                verify(recovery.trim(), &credentials.recovery)
            } else {
                verify(&pin, &credentials.pin)
            };
            if !valid {
                core.catalog
                    .set_setting("personal_retry", (now + 5).to_string())?;
                return Err(error("Incorrect credential"));
            }
            if operation == "reset" {
                credentials.pin = hash(&pin)?;
                core.catalog
                    .set_setting("personal_credentials", serde_json::to_string(&credentials)?)?;
            }
        }
        _ => {
            return Err(error(
                "Personal Vault setup status changed. Reopen this view.",
            ))
        }
    }
    let token = Uuid::new_v4().to_string();
    *session = Some((token.clone(), Instant::now()));
    gate.configured = true;
    gate.token = Some(token);
    Ok(gate)
}
fn authorize(core: &Core, token: &str) -> AppResult<()> {
    core.ensure_unlocked()?;
    let mut session = core.personal_session.lock().unwrap();
    if let Some((expected, last)) = session.as_mut() {
        if last.elapsed() >= Duration::from_secs(300) {
            session.take();
        } else if expected == token {
            *last = Instant::now();
            return Ok(());
        }
    }
    Err(error("Personal Vault is locked"))
}
fn database(core: &Core) -> AppResult<rusqlite::Connection> {
    let db = core.catalog.connection()?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS personal_files(id TEXT PRIMARY KEY, account TEXT NOT NULL, message INTEGER NOT NULL, name TEXT NOT NULL, nonce TEXT NOT NULL)")?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS personal_parts(file_id TEXT PRIMARY KEY REFERENCES personal_files(id) ON DELETE CASCADE, sealed TEXT NOT NULL, nonce TEXT NOT NULL, size INTEGER NOT NULL)")?;
    Ok(db)
}
#[tauri::command]
pub fn personal_files(
    state: State<'_, AppState>,
    token: String,
) -> AppResult<Vec<(String, String, Option<u64>)>> {
    authorize(&state.0, &token)?;
    let db = database(&state.0)?;
    let mut q = db.prepare("SELECT f.id,f.name,f.nonce,p.size FROM personal_files f LEFT JOIN personal_parts p ON p.file_id=f.id ORDER BY f.rowid DESC")?;
    let mut rows = q.query([])?;
    let mut files = Vec::new();
    while let Some(row) = rows.next()? {
        let bytes = state
            .0
            .master
            .open_metadata(&row.get::<_, String>(1)?, &row.get::<_, String>(2)?)?;
        files.push((
            row.get(0)?,
            String::from_utf8(bytes).map_err(|_| error("Invalid filename"))?,
            row.get(3)?,
        ));
    }
    Ok(files)
}
#[tauri::command]
pub async fn personal_transfer(
    state: State<'_, AppState>,
    token: String,
    action: String,
    account: String,
    id: String,
    path: String,
    progress: Channel<TransferProgress>,
) -> AppResult<()> {
    let core = &state.0;
    authorize(core, &token)?;
    let db = database(core)?;
    let work = core.work_dir.join("personal-transfers");
    fs::create_dir_all(&work)?;
    let temp = tempfile::tempdir_in(work)?;
    let blob = temp.path().join("private.bin");
    if action == "add" {
        let source = Path::new(&path);
        let metadata = source.metadata()?;
        if !metadata.is_file() {
            return Err(error("Choose a regular file"));
        }
        let size = metadata.len();
        let name = source
            .file_name()
            .ok_or_else(|| error("Missing filename"))?
            .to_string_lossy();
        let (name, nonce) = core.master.seal_metadata(name.as_bytes())?;
        let file_id = Uuid::new_v4().to_string();
        let _reservation = core.reserve_upload(&file_id, size, true)?;
        let (tx, mut rx) =
            tokio::sync::mpsc::channel::<(PreparedChunk, std::sync::mpsc::Sender<()>)>(1);
        let prep_core = core.clone();
        let prep_token = token.clone();
        let work = temp.path().to_owned();
        let source = source.to_owned();
        let prep_progress = progress.clone();
        let network_started = Arc::new(AtomicBool::new(false));
        let prep_network_started = network_started.clone();
        let disk_exhausted = Arc::new(AtomicBool::new(false));
        let prep_disk_exhausted = disk_exhausted.clone();
        let producer = tokio::task::spawn_blocking(move || {
            let mut last_report = None;
            prepare_upload_streaming_with_progress(
                &source,
                &work,
                true,
                &prep_core.master,
                |bytes, total| {
                    if last_report
                        .is_none_or(|last: Instant| last.elapsed() >= Duration::from_millis(250))
                    {
                        if !prep_network_started.load(Ordering::Relaxed) {
                            report(&prep_progress, "Preparing", bytes, total);
                        }
                        last_report = Some(Instant::now());
                        if fs2::available_space(&work).unwrap_or(0)
                            < crate::storage::UPLOAD_DISK_RESERVE
                        {
                            prep_disk_exhausted.store(true, Ordering::Relaxed);
                            return false;
                        }
                    }
                    authorize(&prep_core, &prep_token).is_ok()
                },
                |chunk| {
                    let (ack, done) = std::sync::mpsc::channel();
                    tx.blocking_send((chunk, ack)).is_ok() && done.recv().is_ok()
                },
            )
        });
        let mut chunks = Vec::new();
        let mut sent = 0u64;
        let mut failure = None;
        while let Some((chunk, ack)) = rx.recv().await {
            network_started.store(true, Ordering::Relaxed);
            let plain_size = match crate::chunker::encrypted_chunk_plain_size(chunk.size) {
                Ok(bytes) => bytes,
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            };
            let mut last_report = None;
            match core
                .telegram
                .upload_document(
                    &account,
                    &chunk.path,
                    "#TiVaultPersonalPart v2",
                    |bytes, total| {
                        if last_report.is_none_or(|last: Instant| {
                            last.elapsed() >= Duration::from_millis(250)
                        }) || bytes == total
                        {
                            report(
                                &progress,
                                "Uploading",
                                sent + bytes.saturating_mul(plain_size) / total.max(1),
                                size,
                            );
                            last_report = Some(Instant::now());
                        }
                        authorize(core, &token).is_ok()
                    },
                )
                .await
            {
                Ok(message_id) => chunks.push(ChunkRecord {
                    index: chunk.index,
                    message_id,
                    size: chunk.size,
                    sha256: chunk.sha256,
                }),
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
            sent += plain_size;
            if let Err(error) = fs::remove_file(&chunk.path) {
                failure = Some(error.into());
                break;
            }
            let _ = ack.send(());
        }
        drop(rx);
        let prepared = producer
            .await
            .map_err(|_| error("File preparation stopped"))
            .and_then(|result| result);
        let inserted = (|| -> AppResult<()> {
            if let Some(failure) = failure {
                return Err(failure);
            }
            if disk_exhausted.load(Ordering::Relaxed) {
                return Err(error("Disk space became too low while preparing the upload. Free some disk space and try again."));
            }
            let prepared = prepared?;
            if sent != size {
                return Err(error("The source file changed during upload"));
            }
            authorize(core, &token)?;
            let manifest = PrivateParts {
                size,
                hash: prepared.original_sha256,
                wrapped_key: prepared
                    .wrapped_key
                    .ok_or_else(|| error("Missing private file key"))?,
                key_nonce: prepared
                    .key_nonce
                    .ok_or_else(|| error("Missing private file nonce"))?,
                chunks: chunks.clone(),
            };
            let (sealed, manifest_nonce) =
                core.master.seal_metadata(&serde_json::to_vec(&manifest)?)?;
            let tx = db.unchecked_transaction()?;
            tx.execute(
                "INSERT INTO personal_files VALUES(?1,?2,0,?3,?4)",
                params![file_id, account, name, nonce],
            )?;
            tx.execute(
                "INSERT INTO personal_parts VALUES(?1,?2,?3,?4)",
                params![file_id, sealed, manifest_nonce, size],
            )?;
            tx.commit()?;
            Ok(())
        })();
        if let Err(error) = inserted {
            let ids = chunks
                .iter()
                .map(|chunk| chunk.message_id)
                .collect::<Vec<_>>();
            if !ids.is_empty() {
                if let Err(cleanup) = core.telegram.delete_messages(&account, &ids).await {
                    return Err(AppError::Message(format!(
                        "{error}. Telegram could not remove the incomplete upload: {cleanup}"
                    )));
                }
            }
            return Err(error);
        }
    } else {
        let (account, message): (String, i64) = db.query_row(
            "SELECT account,message FROM personal_files WHERE id=?1",
            [&id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let parts = db
            .query_row(
                "SELECT sealed,nonce FROM personal_parts WHERE file_id=?1",
                [&id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
            .map(|(sealed, nonce)| -> AppResult<PrivateParts> {
                Ok(serde_json::from_slice(
                    &core.master.open_metadata(&sealed, &nonce)?,
                )?)
            })
            .transpose()?;
        match action.as_str() {
            "delete" => {
                let ids = parts.as_ref().map_or_else(
                    || vec![message],
                    |parts| parts.chunks.iter().map(|chunk| chunk.message_id).collect(),
                );
                core.telegram.delete_messages(&account, &ids).await?;
                db.execute("DELETE FROM personal_files WHERE id=?1", [id])?;
            }
            "save" => {
                let dest = Path::new(&path);
                let mut output = tempfile::NamedTempFile::new_in(
                    dest.parent().ok_or_else(|| error("Choose a destination"))?,
                )?;
                if let Some(parts) = parts {
                    let key = Zeroizing::new(
                        core.master
                            .unwrap_file_key(&parts.wrapped_key, &parts.key_nonce)?,
                    );
                    let mut bytes = 0;
                    for chunk in &parts.chunks {
                        let plain_size = crate::chunker::encrypted_chunk_plain_size(chunk.size)?;
                        let mut last_report = None;
                        core.telegram
                            .download_document(
                                &account,
                                chunk.message_id,
                                &blob,
                                |received, total| {
                                    if last_report.is_none_or(|last: Instant| {
                                        last.elapsed() >= Duration::from_millis(250)
                                    }) || received == total
                                    {
                                        report(
                                            &progress,
                                            "Downloading",
                                            bytes
                                                + received.saturating_mul(plain_size)
                                                    / total.max(1),
                                            parts.size,
                                        );
                                        last_report = Some(Instant::now());
                                    }
                                    total <= crate::chunker::TELEGRAM_SAFE_CHUNK_BYTES
                                        && authorize(core, &token).is_ok()
                                },
                            )
                            .await?;
                        let (input, dest) = (blob.clone(), output.path().to_owned());
                        let key = key.clone();
                        let worker = core.clone();
                        let session = token.clone();
                        let expected = chunk.sha256.clone();
                        bytes += tokio::task::spawn_blocking(move || {
                            if sha256_file(&input)? != expected {
                                return Err(error("Private file part failed verification"));
                            }
                            append_chunk_to_file_with_progress(
                                &input,
                                &dest,
                                true,
                                Some(&key),
                                false,
                                |_| authorize(&worker, &session).is_ok(),
                            )
                        })
                        .await
                        .map_err(|_| error("Private file assembly stopped"))??;
                        fs::remove_file(&blob)?;
                        report(&progress, "Downloading", bytes, parts.size);
                    }
                    let output_path = output.path().to_owned();
                    let hash = tokio::task::spawn_blocking(move || sha256_file(&output_path))
                        .await
                        .map_err(|_| error("Integrity check stopped"))??;
                    if bytes != parts.size || hash != parts.hash {
                        return Err(error("Private file failed verification"));
                    }
                } else {
                    core.telegram
                        .download_document(&account, message, &blob, |_, total| {
                            total < LEGACY_LIMIT && authorize(core, &token).is_ok()
                        })
                        .await?;
                    let (sealed, nonce): (String, String) =
                        serde_json::from_reader(fs::File::open(blob)?)?;
                    let plain = Zeroizing::new(core.master.open_metadata(&sealed, &nonce)?);
                    output.write_all(&plain)?;
                }
                authorize(core, &token)?;
                output
                    .persist_noclobber(dest)
                    .map_err(|e| AppError::Io(e.error))?;
            }
            _ => return Err(error("Unknown file action")),
        }
    }
    Ok(())
}
