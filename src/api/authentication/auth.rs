use crate::app::auth_storage::AuthStorage;
use crate::app::config::{Config, CredentialMode};
use crate::helpers::utils;
use anyhow::{Result, anyhow};
use rusqlite::{Connection, params};
use std::sync::atomic::{AtomicBool, Ordering};

use reqwest::Client;
use rpassword;
use serde::Deserialize;

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct TokenResponse {
    Token: String,
}

#[derive(Clone)]
#[allow(non_snake_case)]
pub struct Token {
    pub value: String,
    pub obtained_at: u64,
    pub expires_at: u64,
}

/// Cleared while a full-screen TUI owns the terminal, so re-authentication never prompts
/// for a password or prints over the dashboard.
static INTERACTIVE: AtomicBool = AtomicBool::new(true);
/// Serializes logins so concurrent requests that all hit a 401 share one new token.
static LOGIN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub fn set_interactive(interactive: bool) {
    INTERACTIVE.store(interactive, Ordering::Relaxed);
}

pub fn is_interactive() -> bool {
    INTERACTIVE.load(Ordering::Relaxed)
}

/// The stored token, if it has not expired yet. Never contacts the controller.
pub fn cached_token() -> Option<Token> {
    load_token()
        .ok()
        .flatten()
        .filter(|token| token.expires_at > utils::current_timestamp())
}

pub async fn authenticate(config: &Config) -> Result<Token> {
    if let Some(token) = cached_token() {
        return Ok(token);
    }
    let _guard = LOGIN.lock().await;
    if let Some(token) = cached_token() {
        return Ok(token);
    }
    login(config).await
}

/// Called after the controller rejected `stale`. Logs in again unless another request
/// already replaced that token.
pub async fn reauthenticate(config: &Config, stale: &str) -> Result<Token> {
    let _guard = LOGIN.lock().await;
    if let Some(token) = cached_token()
        && token.value != stale
    {
        return Ok(token);
    }
    login(config).await
}

async fn login(config: &Config) -> Result<Token> {
    let password = match config.credential_mode {
        CredentialMode::StoreOnDevice => {
            let auth_storage = AuthStorage::new(crate::app::config::get_credentials_db_path())?;
            match auth_storage.get_credentials(&config.username) {
                Ok(pwd) => pwd,
                Err(e) => {
                    return Err(anyhow!(
                        "Could not retrieve credentials for user '{}': {}. \
                     Please run 'app config reset-credentials' and reconfigure.",
                        config.username,
                        e
                    ));
                }
            }
        }
        CredentialMode::SessionOnly if !is_interactive() => {
            return Err(anyhow!(
                "Session expired; exit the dashboard and run a command to log in again"
            ));
        }
        CredentialMode::SessionOnly => {
            rpassword::prompt_password(format!("Password for {}: ", config.username))
                .map_err(|e| anyhow!("Failed to read password: {}", e))?
        }
    };

    let client = Client::builder()
        .danger_accept_invalid_certs(!config.verify_ssl)
        .build()?;

    let auth_url = format!("{}/dna/system/api/v1/auth/token", config.dnac_url);

    let resp = client
        .post(&auth_url)
        .basic_auth(&config.username, Some(&password))
        .send()
        .await?;

    if !resp.status().is_success() {
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(anyhow!(
                "Authentication failed: Invalid credentials. Please run 'app config reset' to reconfigure."
            ));
        } else {
            return Err(anyhow!(
                "Authentication failed with status: {} - {}",
                resp.status(),
                resp.status().canonical_reason().unwrap_or("Unknown error")
            ));
        }
    }

    let token_resp: TokenResponse = resp.json().await?;

    let obtained_at = utils::current_timestamp();
    let expires_at = obtained_at + 60 * 60 * 1000; // Token valid for 1 hour (timestamps are ms)

    let token = Token {
        value: token_resp.Token,
        obtained_at,
        expires_at,
    };

    // Store the token
    store_token(&token)?;

    Ok(token)
}

// Functions to store and load the token
fn store_token(token: &Token) -> Result<()> {
    let db_path = crate::app::config::get_credentials_db_path();
    let conn = Connection::open(db_path)?;

    create_tables(&conn)?;

    conn.execute(
        "DELETE FROM token", // Clear any existing token
        [],
    )?;

    conn.execute(
        "INSERT INTO token (value, obtained_at, expires_at) VALUES (?1, ?2, ?3)",
        params![token.value, token.obtained_at, token.expires_at],
    )?;

    Ok(())
}

fn load_token() -> Result<Option<Token>> {
    let db_path = crate::app::config::get_credentials_db_path();
    let conn = Connection::open(db_path)?;

    create_tables(&conn)?;

    let mut stmt = conn.prepare("SELECT value, obtained_at, expires_at FROM token LIMIT 1")?;
    let mut rows = stmt.query([])?;

    if let Some(row) = rows.next()? {
        let value: String = row.get(0)?;
        let obtained_at: u64 = row.get(1)?;
        let expires_at: u64 = row.get(2)?;

        Ok(Some(Token {
            value,
            obtained_at,
            expires_at,
        }))
    } else {
        Ok(None)
    }
}

fn create_tables(conn: &Connection) -> Result<()> {
    conn.execute(
        "CREATE TABLE IF NOT EXISTS token (
            id INTEGER PRIMARY KEY,
            value TEXT NOT NULL,
            obtained_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL
        )",
        [],
    )?;

    Ok(())
}
