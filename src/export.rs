//! Export activity logs to CSV or JSON in the user's Downloads folder.

use std::fs;
use std::path::PathBuf;

use chrono::{Local, TimeZone};
use serde::Serialize;

use crate::store::ActivityEntry;

#[derive(Serialize)]
struct JsonEntry<'a> {
    id: i64,
    user_id: i64,
    user_name: &'a str,
    event_type: &'a str,
    chat_id: i64,
    chat_title: &'a str,
    duration_sec: i64,
    timestamp: i64,
    local_time: String,
}

fn format_ts(ts: i64) -> String {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .map_or_else(|| ts.to_string(), |d| d.format("%Y-%m-%d %H:%M:%S").to_string())
}

fn export_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(dirs::desktop_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn csv_escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_owned()
    }
}

pub fn export_csv(entries: &[ActivityEntry]) -> std::io::Result<PathBuf> {
    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    let path = export_dir().join(format!("oxitrack-log-{stamp}.csv"));
    let mut out = String::from("timestamp,local_time,user_id,user_name,event_type,chat_id,chat_title,duration_sec\n");
    for e in entries {
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{}\n",
            e.timestamp,
            csv_escape(&format_ts(e.timestamp)),
            e.user_id,
            csv_escape(&e.user_name),
            csv_escape(&e.event_type),
            e.chat_id,
            csv_escape(&e.chat_title),
            e.duration_sec,
        ));
    }
    fs::write(&path, out)?;
    Ok(path)
}

pub fn export_json(entries: &[ActivityEntry]) -> std::io::Result<PathBuf> {
    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    let path = export_dir().join(format!("oxitrack-log-{stamp}.json"));
    let wrapped: Vec<JsonEntry<'_>> = entries
        .iter()
        .map(|e| JsonEntry {
            id: e.id,
            user_id: e.user_id,
            user_name: &e.user_name,
            event_type: &e.event_type,
            chat_id: e.chat_id,
            chat_title: &e.chat_title,
            duration_sec: e.duration_sec,
            timestamp: e.timestamp,
            local_time: format_ts(e.timestamp),
        })
        .collect();
    let json = serde_json::to_string_pretty(&wrapped).map_err(std::io::Error::other)?;
    fs::write(&path, json)?;
    Ok(path)
}
