use super::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Default)]
pub(super) struct Feed {
    pub recommendations: Vec<Media>,
    pub next: Vec<(Media, u16, u16)>,
}

impl Service {
    pub(super) async fn feed(&mut self, a: &Account) {
        let mut feed: Feed = serde_json::from_str(&a.feed).unwrap_or_default();
        if now() - a.fetched < 3600
            && a.activities == self.db.trakt_account().unwrap_or_default().activities
        {
            return;
        }
        let mut recommendations = Vec::new();
        for (path, kind) in [("movies", MediaKind::Movie), ("shows", MediaKind::Series)] {
            if let Ok(reply) = self
                .api(
                    &format!(
                        "recommendations/{path}?ignore_watched=true&limit=12&extended=full,images"
                    ),
                    None,
                )
                .await
                && let Some(items) = reply.data.as_array()
            {
                recommendations.extend(items.iter().filter_map(|item| account::media(item, kind)));
            }
        }
        recommendations.sort_by_key(|m| m.kind == MediaKind::Series);
        let mut shows = recommendations
            .split_off(recommendations.partition_point(|m| m.kind == MediaKind::Movie));
        for (i, show) in shows.drain(..).enumerate() {
            recommendations.insert((2 * i + 1).min(recommendations.len()), show);
        }
        feed.recommendations = recommendations;
        feed.next.clear();
        for id in self.db.trakt_started().unwrap_or_default() {
            let Some((_, number)) = account::identity(&id) else {
                continue;
            };
            let Ok(reply) = self
                .api(
                    &format!("shows/{number}/progress/watched?extended=full&specials=false"),
                    None,
                )
                .await
            else {
                break;
            };
            let episode = &reply.data["next_episode"];
            if let (Some(season), Some(n), Some(date)) = (
                episode["season"].as_u64(),
                episode["number"].as_u64(),
                timestamp(&episode["first_aired"]),
            ) && date <= now()
                && season > 0
                && n > 0
                && season <= 65535
                && n <= 65535
                && let Some(media) = stored_media(&self.db, &id)
            {
                feed.next.push((media, season as u16, n as u16));
            }
            if feed.next.len() >= 12 {
                break;
            }
        }
        if let Ok(data) = serde_json::to_string(&feed) {
            let _ = self.db.trakt_cache(&a.owner, &data, now());
        }
    }
}
