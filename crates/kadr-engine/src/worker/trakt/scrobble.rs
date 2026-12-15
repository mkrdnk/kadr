use super::*;

#[derive(Default)]
pub(in crate::worker) struct Scrobble {
    stopped: bool,
    last: Option<(f64, bool, i64)>,
}
impl Scrobble {
    fn update(&mut self, pos: f64, paused: Option<bool>, at: i64) -> Option<&'static str> {
        let Some((previous, was_paused, sent)) = self.last else {
            self.last = Some((pos, paused.unwrap_or(false), at));
            return Some(if paused == Some(true) {
                "pause"
            } else {
                "start"
            });
        };
        let paused = paused.unwrap_or((pos - previous).abs() < 0.01);
        let send =
            paused != was_paused || (pos - previous).abs() > 5. || !paused && at - sent >= 600;
        self.last = Some((pos, paused, if send { at } else { sent }));
        send.then_some(if paused { "pause" } else { "start" })
    }
}
pub(in crate::worker) fn record(
    db: &mut Storage,
    active: &mut Active,
    paused: Option<bool>,
    stop: bool,
) {
    if active.scrobble.stopped {
        return;
    }
    let Some(p) = active
        .last_progress
        .as_ref()
        .filter(|_| active.progress_saved && !active.progress_failed)
    else {
        return;
    };
    if !matches!(active.origin, ProgressOrigin::Kadr | ProgressOrigin::Mpv)
        || !p.position_seconds.is_finite()
        || p.position_seconds < 0.
    {
        return;
    }
    let Some(duration) = p.duration_seconds.filter(|d| d.is_finite() && *d > 0.) else {
        return;
    };
    if !matches!(
        (
            account::identity(p.target.media_id.as_str()),
            p.target.episode
        ),
        (Some((MediaKind::Movie, _)), None) | (Some((MediaKind::Series, _)), Some(_))
    ) {
        return;
    }
    let percent = (100. * p.position_seconds / duration).clamp(0., 100.);
    active.scrobble.stopped = stop;
    let action = if stop {
        Some("stop")
    } else {
        active.scrobble.update(p.position_seconds, paused, now())
    };
    if let Some(action) = action {
        active.progress_failed = db
            .trakt_change(std::slice::from_ref(&p.target), action, now(), percent)
            .is_err();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transitions_and_seek() {
        let mut s = Scrobble::default();
        assert_eq!(s.update(1., None, 0), Some("start"));
        assert_eq!(s.update(2., None, 1), None);
        assert_eq!(s.update(2., None, 2), Some("pause"));
        assert_eq!(s.update(2., None, 3), None);
        assert_eq!(s.update(3., None, 4), Some("start"));
        assert_eq!(s.update(100., Some(false), 5), Some("start"));
    }
}
