use crate::{
    commands::AppState,
    core::Core,
    error::{AppError, AppResult},
};
use argon2::{password_hash::SaltString, Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use rand::RngCore;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    time::{Duration, Instant},
};
use tauri::State;
use uuid::Uuid;
use zeroize::Zeroizing;

const LIMIT: u64 = 64 * 1024 * 1024;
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
    Ok(db)
}
#[tauri::command]
pub fn personal_files(
    state: State<'_, AppState>,
    token: String,
) -> AppResult<Vec<(String, String)>> {
    authorize(&state.0, &token)?;
    let db = database(&state.0)?;
    let mut q = db.prepare("SELECT id,name,nonce FROM personal_files ORDER BY rowid DESC")?;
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
) -> AppResult<()> {
    let core = &state.0;
    authorize(core, &token)?;
    let db = database(core)?;
    let temp = tempfile::tempdir_in(&core.work_dir)?;
    let blob = temp.path().join("private.bin");
    if action == "add" {
        let source = Path::new(&path);
        let input = fs::File::open(source)?;
        if !input.metadata()?.is_file() || input.metadata()?.len() > LIMIT {
            return Err(error("Choose a file up to 64 MiB"));
        }
        let mut plain = Zeroizing::new(Vec::new());
        input.take(LIMIT + 1).read_to_end(&mut plain)?;
        if plain.len() as u64 > LIMIT {
            return Err(error("File exceeds 64 MiB"));
        }
        let sealed = core.master.seal_metadata(&plain)?;
        fs::write(&blob, serde_json::to_vec(&sealed)?)?;
        let name = source
            .file_name()
            .ok_or_else(|| error("Missing filename"))?
            .to_string_lossy();
        let (name, nonce) = core.master.seal_metadata(name.as_bytes())?;
        authorize(core, &token)?;
        let message = core
            .telegram
            .upload_document(&account, &blob, "#TiVaultPersonal v1", |_, _| true)
            .await?;
        let inserted = db.execute(
            "INSERT INTO personal_files VALUES(?1,?2,?3,?4,?5)",
            params![Uuid::new_v4().to_string(), account, message, name, nonce],
        );
        if let Err(e) = inserted {
            core.telegram.delete_messages(&account, &[message]).await?;
            return Err(e.into());
        }
    } else {
        let (account, message): (String, i64) = db.query_row(
            "SELECT account,message FROM personal_files WHERE id=?1",
            [&id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        match action.as_str() {
            "delete" => {
                core.telegram.delete_messages(&account, &[message]).await?;
                db.execute("DELETE FROM personal_files WHERE id=?1", [id])?;
            }
            "save" => {
                core.telegram
                    .download_document(&account, message, &blob, |_, total| total < 2 * LIMIT)
                    .await?;
                let (sealed, nonce): (String, String) =
                    serde_json::from_reader(fs::File::open(blob)?)?;
                let plain = Zeroizing::new(core.master.open_metadata(&sealed, &nonce)?);
                authorize(core, &token)?;
                let dest = Path::new(&path);
                let mut output = tempfile::NamedTempFile::new_in(
                    dest.parent().ok_or_else(|| error("Choose a destination"))?,
                )?;
                output.write_all(&plain)?;
                output
                    .persist_noclobber(dest)
                    .map_err(|e| AppError::Io(e.error))?;
            }
            _ => return Err(error("Unknown file action")),
        }
    }
    Ok(())
}
