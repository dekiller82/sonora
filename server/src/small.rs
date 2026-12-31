//! Small copies of songs for mobile connections. Each second is encoded when it is sent, so nothing is kept on the disk.

use crate::{App, scan};
use anyhow::{Result, ensure};
use axum::body::{Body, Bytes};
use sonora_media::small::{Length, Plan, RATES, Small};
use std::path::PathBuf;
use std::sync::Arc;

pub struct Copy {
    path: PathBuf,
    pub plan: Plan,
}

/// The copy of a track, or `None` when there is no such track.
pub async fn copy(app: &Arc<App>, id: &str, kbps: u32) -> Result<Option<Copy>> {
    ensure!(RATES.contains(&kbps), "The server does not know this quality.");
    let Some((path, mtime, _)) = scan::track_path(app, id)? else { return Ok(None) };
    let known = app.lengths.lock().unwrap().get(id).filter(|l| l.0 == mtime).map(|l| l.1);
    let length = match known {
        Some(l) => l,
        None => {
            let file = path.clone();
            let l = tokio::task::spawn_blocking(move || Length::of(&file)).await??;
            app.lengths.lock().unwrap().insert(id.to_owned(), (mtime, l));
            l
        }
    };
    Ok(Some(Copy { path, plan: Plan::new(length, kbps)? }))
}

impl Copy {
    /// The bytes `from..=to`. They are encoded no faster than the app takes them.
    pub fn read(self, from: u64, to: u64) -> Body {
        let head = self.plan.head.len() as u64;
        let first = from.saturating_sub(head) / self.plan.page();
        let start = if from < head { Bytes::from(self.plan.head.clone()) } else { Bytes::new() };
        let at = if from < head { 0 } else { head + first * self.plan.page() };
        let parts = futures_util::stream::try_unfold((self, None, start, at), move |(copy, small, ready, at)| async move {
            if at > to {
                return Ok::<_, anyhow::Error>(None);
            }
            let (copy, small, piece) = if ready.is_empty() {
                tokio::task::spawn_blocking(move || {
                    let mut s = match small {
                        Some(s) => s,
                        None => Small::open(&copy.path, copy.plan.clone(), first)?,
                    };
                    let page = s.next_page()?.unwrap_or_default();
                    anyhow::Ok((copy, Some(s), Bytes::from(page)))
                })
                .await?
                .inspect_err(|e| tracing::warn!("cannot make a small copy: {e:#}"))?
            } else {
                (copy, small, ready)
            };
            ensure!(!piece.is_empty(), "a small copy ended early");
            let end = at + piece.len() as u64;
            let part = piece.slice(from.saturating_sub(at).min(piece.len() as u64) as usize..(to + 1 - at).min(piece.len() as u64) as usize);
            Ok(Some((part, (copy, small, Bytes::new(), end))))
        });
        Body::from_stream(parts)
    }
}
