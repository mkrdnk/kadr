use kadr_media::embedded::State;
use tokio_util::sync::{CancellationToken, DropGuard};

#[cfg(target_os = "linux")]
#[path = "inhibitor/linux.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "inhibitor/macos.rs"]
mod platform;

const REASON: &str = "Kadr is playing a video";

#[derive(Default)]
pub(super) struct PlaybackInhibitor {
    playing: Option<DropGuard>,
}

impl PlaybackInhibitor {
    pub(super) fn for_session(headless: bool) -> Option<Self> {
        (!headless && cfg!(any(target_os = "linux", target_os = "macos"))).then(Self::default)
    }

    pub(super) fn update(&mut self, state: &State) {
        self.update_with(state, |stop| {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tokio::spawn(platform::inhibit(stop));
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            drop(stop);
        });
    }

    fn update_with(&mut self, state: &State, inhibit: impl FnOnce(CancellationToken)) {
        let playing = state.loaded && !state.paused && !state.completed && !state.failed;
        match (playing, self.playing.is_some()) {
            (true, false) => {
                let stop = CancellationToken::new();
                self.playing = Some(stop.clone().drop_guard());
                inhibit(stop);
            }
            (false, true) => self.playing = None,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_embedded_playback_without_restarting_during_buffering_or_seek() {
        let mut inhibitor = PlaybackInhibitor::default();
        let mut state = State::default();
        let mut requests = Vec::new();
        inhibitor.update_with(&state, |stop| requests.push(stop));
        assert!(requests.is_empty());

        state.loaded = true;
        inhibitor.update_with(&state, |stop| requests.push(stop));
        state.buffering = true;
        inhibitor.update_with(&state, |stop| requests.push(stop));
        state.seeking = true;
        inhibitor.update_with(&state, |stop| requests.push(stop));
        assert_eq!(requests.len(), 1);
        assert!(!requests[0].is_cancelled());

        state.paused = true;
        inhibitor.update_with(&state, |stop| requests.push(stop));
        assert!(requests[0].is_cancelled());
        state.paused = false;
        inhibitor.update_with(&state, |stop| requests.push(stop));
        assert_eq!(requests.len(), 2);
        assert!(!requests[1].is_cancelled());

        state.completed = true;
        inhibitor.update_with(&state, |stop| requests.push(stop));
        assert!(requests[1].is_cancelled());
        assert_eq!(requests.len(), 2);
    }

    #[test]
    fn releases_on_error_and_cancels_pending_requests_on_close() {
        let mut player = PlaybackInhibitor::default();
        let mut state = State {
            loaded: true,
            ..State::default()
        };
        let mut requests = Vec::new();
        player.update_with(&state, |stop| requests.push(stop));
        state.failed = true;
        player.update_with(&state, |stop| requests.push(stop));
        assert_eq!(requests.len(), 1);
        assert!(requests[0].is_cancelled());

        let mut replacement = PlaybackInhibitor::default();
        state.failed = false;
        replacement.update_with(&state, |stop| requests.push(stop));
        drop(player);
        assert!(!requests[1].is_cancelled());
        drop(replacement);
        assert!(requests[1].is_cancelled());
    }

    #[test]
    fn skips_headless_sessions() {
        assert!(PlaybackInhibitor::for_session(true).is_none());
    }
}
