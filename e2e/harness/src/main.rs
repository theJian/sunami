mod pty;
mod vt;

use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::pty::PtySession;
use crate::vt::{MouseReq, VtProfile};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    id: u64,
    cmd: String,
    #[serde(flatten)]
    payload: Value,
}

#[derive(Debug, Serialize)]
struct Response {
    id: u64,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpawnPayload {
    argv: Vec<String>,
    #[serde(default = "default_cols")]
    cols: u16,
    #[serde(default = "default_rows")]
    rows: u16,
    #[serde(default = "default_cell_w")]
    cell_w: u16,
    #[serde(default = "default_cell_h")]
    cell_h: u16,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default)]
    env_remove: Vec<String>,
    #[serde(default)]
    profile: VtProfile,
}

fn default_cols() -> u16 {
    80
}
fn default_rows() -> u16 {
    25
}
fn default_cell_w() -> u16 {
    10
}
fn default_cell_h() -> u16 {
    20
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeyPayload {
    key: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TextPayload {
    text: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResizePayload {
    cols: u16,
    rows: u16,
    #[serde(default)]
    cell_w: Option<u16>,
    #[serde(default)]
    cell_h: Option<u16>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PixelAtPayload {
    x_px: u32,
    y_px: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DumpArtifactsPayload {
    dir: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SignalPayload {
    signal: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClosePayload {
    #[serde(default = "default_close_timeout")]
    timeout_ms: u64,
}

fn default_close_timeout() -> u64 {
    3000
}

fn handle_command(session: &mut Option<PtySession>, req: Request) -> Result<Value> {
    match req.cmd.as_str() {
        "spawn" => {
            if session.is_some() {
                bail!("session already spawned");
            }
            let p: SpawnPayload = serde_json::from_value(req.payload)?;
            let s = PtySession::spawn(
                &p.argv,
                p.cols,
                p.rows,
                p.cell_w,
                p.cell_h,
                p.cwd.as_deref(),
                &p.env,
                &p.env_remove,
                p.profile,
            )?;
            let pid = s.pid();
            *session = Some(s);
            Ok(json!({ "pid": pid }))
        }
        "press" => {
            let s = session.as_ref().context("no active session")?;
            let p: KeyPayload = serde_json::from_value(req.payload)?;
            s.press(&p.key)?;
            Ok(json!({}))
        }
        "type" => {
            let s = session.as_ref().context("no active session")?;
            let p: TextPayload = serde_json::from_value(req.payload)?;
            s.type_text(&p.text)?;
            Ok(json!({}))
        }
        "paste" => {
            let s = session.as_ref().context("no active session")?;
            let p: TextPayload = serde_json::from_value(req.payload)?;
            s.paste(&p.text)?;
            Ok(json!({}))
        }
        "mouse" => {
            let s = session.as_ref().context("no active session")?;
            let p: MouseReq = serde_json::from_value(req.payload)?;
            s.mouse(&p)?;
            Ok(json!({}))
        }
        "resize" => {
            let s = session.as_mut().context("no active session")?;
            let p: ResizePayload = serde_json::from_value(req.payload)?;
            s.resize(p.cols, p.rows, p.cell_w, p.cell_h)?;
            Ok(json!({}))
        }
        "screen" => {
            let s = session.as_ref().context("no active session")?;
            Ok(serde_json::to_value(s.screen())?)
        }
        "placements" => {
            let s = session.as_ref().context("no active session")?;
            Ok(serde_json::to_value(s.placements())?)
        }
        "pixel_at" => {
            let s = session.as_ref().context("no active session")?;
            let p: PixelAtPayload = serde_json::from_value(req.payload)?;
            Ok(serde_json::to_value(s.pixel_at(p.x_px, p.y_px))?)
        }
        "dump_artifacts" => {
            let s = session.as_ref().context("no active session")?;
            let p: DumpArtifactsPayload = serde_json::from_value(req.payload)?;
            Ok(serde_json::to_value(s.dump_artifacts(&p.dir)?)?)
        }
        "status" => {
            let s = session.as_ref().context("no active session")?;
            Ok(serde_json::to_value(s.status()?)?)
        }
        "osc52" => {
            let s = session.as_ref().context("no active session")?;
            Ok(serde_json::to_value(s.osc52())?)
        }
        "signal" => {
            let s = session.as_ref().context("no active session")?;
            let p: SignalPayload = serde_json::from_value(req.payload)?;
            s.send_signal(&p.signal)?;
            Ok(json!({}))
        }
        "close" => {
            let p: ClosePayload = serde_json::from_value(req.payload).unwrap_or(ClosePayload {
                timeout_ms: default_close_timeout(),
            });
            if let Some(mut s) = session.take() {
                let st = s.close(p.timeout_ms)?;
                Ok(serde_json::to_value(st)?)
            } else {
                Ok(json!({ "exitCode": null, "signal": null }))
            }
        }
        other => bail!("unknown command '{other}'"),
    }
}

fn main() -> Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let mut session: Option<PtySession> = None;

    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Request = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(err) => {
                let resp = Response {
                    id: 0,
                    ok: false,
                    result: None,
                    error: Some(format!("invalid JSON request: {err}")),
                };
                serde_json::to_writer(&mut out, &resp)?;
                out.write_all(b"\n")?;
                out.flush()?;
                continue;
            }
        };

        let id = req.id;
        let resp = match handle_command(&mut session, req) {
            Ok(val) => Response {
                id,
                ok: true,
                result: Some(val),
                error: None,
            },
            Err(err) => Response {
                id,
                ok: false,
                result: None,
                error: Some(format!("{err:#}")),
            },
        };
        serde_json::to_writer(&mut out, &resp)?;
        out.write_all(b"\n")?;
        out.flush()?;
    }

    drop(session);
    Ok(())
}
