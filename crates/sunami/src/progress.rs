use std::fmt::Write;
use std::time::Duration;

use sunami_proto::{BufferId, PaneContentSnapshot, WindowRenderSnapshot};
use tokio::time::Instant;

use crate::terminal::CLEAR_PROGRESS;

const START: u8 = 8;
const CEILING: u8 = 95;
const RAMP_SECONDS: f64 = 1.4;
const FRAME: Duration = Duration::from_millis(16);
const TRANSITION: Duration = Duration::from_millis(250);
const LINGER: Duration = Duration::from_millis(200);
const KEEPALIVE: Duration = Duration::from_secs(1);

#[derive(Debug, Default)]
pub(crate) struct PageProgress {
    active: Option<Animation>,
}

#[derive(Debug)]
struct Animation {
    buffer: BufferId,
    since: Instant,
    from: u8,
    target: u8,
    shown: u8,
    deadline: Instant,
}

impl Animation {
    fn percent(&self, now: Instant) -> u8 {
        let elapsed = now.duration_since(self.since).as_secs_f64();
        let remaining = (1.0 - elapsed / TRANSITION.as_secs_f64()).max(0.0);
        let gap = f64::from(self.target - self.from) * remaining.powi(2);
        if self.target == 100 {
            return (100.0 - gap) as u8;
        }
        // Ease into each browser milestone while continuing to move on slow pages.
        let ramp = f64::from(CEILING - self.target) * (-elapsed / RAMP_SECONDS).exp();
        (f64::from(CEILING) - ramp - gap).round() as u8
    }

    fn next_delay(&self, now: Instant, percent: u8) -> Duration {
        if percent == 100 {
            return LINGER;
        }
        if self.target == 100 || (self.from != self.target && now - self.since < TRANSITION) {
            return FRAME;
        }
        if percent == CEILING {
            return KEEPALIVE;
        }
        // As the ramp slows, wake roughly once per percentage point.
        Duration::from_secs_f64(RAMP_SECONDS / f64::from(CEILING - percent)).clamp(FRAME, KEEPALIVE)
    }
}

impl PageProgress {
    pub fn deadline(&self) -> Option<Instant> {
        self.active.as_ref().map(|a| a.deadline)
    }

    pub fn shown(&self) -> Option<u8> {
        self.active.as_ref().map(|a| a.shown)
    }

    pub fn update(&mut self, snap: &WindowRenderSnapshot, now: Instant, out: &mut String) {
        let focused = snap.panes.iter().find(|p| p.pane_id == snap.focused_pane);
        let buffer = focused.and_then(|p| match p.content {
            PaneContentSnapshot::Web { buffer_id, .. } => Some(buffer_id),
            PaneContentSnapshot::Internal(_) => None,
        });
        let status = &snap.status_bar;
        let Some(buffer) = buffer else {
            self.clear(out);
            return;
        };
        if self.active.as_ref().is_some_and(|a| a.buffer != buffer)
            || (!status.loading && status.progress_pct != 100)
        {
            self.clear(out);
        }
        let target = if status.loading {
            status.progress_pct.clamp(START, CEILING)
        } else {
            100
        };
        // Reload can start a fresh document before the old one stops loading.
        let restart = self
            .active
            .as_ref()
            .is_none_or(|a| a.target == 100 || (target == START && a.target != START));
        if status.loading && restart {
            self.active = Some(Animation {
                buffer,
                since: now,
                from: target,
                target,
                shown: target,
                deadline: now + FRAME,
            });
            report(target, out);
        } else if let Some(a) = &mut self.active
            && target > a.target
        {
            a.from = a.shown;
            a.since = now;
            a.target = target.max(a.shown);
            a.deadline = now + FRAME;
        }
    }

    pub fn tick(&mut self, now: Instant, out: &mut String) {
        let Some(a) = &mut self.active else { return };
        if now < a.deadline {
            return;
        }
        if a.shown == 100 {
            self.clear(out);
            return;
        }
        let percent = a.percent(now);
        a.deadline = now + a.next_delay(now, percent);
        if a.shown != percent || (percent == CEILING && a.target != 100) {
            a.shown = percent;
            report(percent, out);
        }
    }

    fn clear(&mut self, out: &mut String) {
        if self.active.take().is_some() {
            out.push_str(CLEAR_PROGRESS);
        }
    }
}

fn report(percent: u8, out: &mut String) {
    let _ = write!(out, "\x1b]9;4;1;{percent}\x1b\\");
}
