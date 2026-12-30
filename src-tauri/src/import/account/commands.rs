//! Tauri commands for the connected account. Each returns where the
//! connection stands; progress and changes also go out as
//! `streaming-account://status`.

use serde_json::Value;
use tauri::State;

use super::AccountImport;
use crate::error::AppResult;
use crate::import::server::device::AtServer;

#[tauri::command]
pub async fn streaming_account_status(at: State<'_, AtServer>) -> AppResult<Value> {
    Ok(at.account_status().await)
}

/// Opens the sign-in page in the browser and waits for its answer. Then the
/// server keeps the account in step when it can, else this device reads it
/// in the background.
#[tauri::command]
pub async fn streaming_account_sign_in(at: State<'_, AtServer>) -> AppResult<Value> {
    at.sign_in().await
}

/// Reads the account now and imports it.
#[tauri::command]
pub async fn streaming_account_read(at: State<'_, AtServer>) -> AppResult<Value> {
    at.read().await
}

/// Stops a sign-in or a read.
#[tauri::command]
pub async fn streaming_account_cancel(at: State<'_, AtServer>) -> AppResult<Value> {
    at.cancel().await
}

#[tauri::command]
pub async fn streaming_account_sign_out(at: State<'_, AtServer>) -> AppResult<Value> {
    at.sign_out().await
}

/// Keeps the developer app's Client ID in the keychain, or removes it
/// (None). It never comes back to the UI; the status says whether one is set.
#[tauri::command]
pub async fn streaming_account_client_id_set(account: State<'_, AccountImport>, at: State<'_, AtServer>, id: Option<String>) -> AppResult<Value> {
    account.set_client_id(id.as_deref())?;
    Ok(at.account_status().await)
}
