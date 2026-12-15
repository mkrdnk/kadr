use super::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Default)]
pub(super) struct Feed {
    #[serde(default)]
    pub dropped_shows: std::collections::HashSet<String>,
    #[serde(default)]
    dropped_at: i64,
    pub recommendations: Vec<Media>,
    pub next: Vec<(Media, u16, u16)>,
}

fn cards(rows: &[Value], kind: MediaKind) -> Vec<Media> {
    let key = if kind == MediaKind::Movie {
        "movie"
    } else {
        "show"
    };
    let mut ids = std::collections::HashSet::new();
    rows.iter()
        .filter_map(|row| account::media(row.get(key).unwrap_or(row), kind))
        .filter(|m| ids.insert(m.id.clone()))
        .take(100)
        .collect()
}

fn mix(movies: Vec<Media>, shows: Vec<Media>) -> Vec<Media> {
    let mut result = Vec::with_capacity(movies.len() + shows.len());
    let mut shows = shows.into_iter();
    for movie in movies {
        result.push(movie);
        result.extend(shows.next());
    }
    result.extend(shows);
    result
}

impl Service {
    pub(super) async fn refresh_dropped(
        &mut self,
        account: &mut Account,
        force: bool,
    ) -> Result<(), Failure> {
        let mut feed: Feed = serde_json::from_str(&account.feed).unwrap_or_default();
        if !force && now() - feed.dropped_at < 3600 {
            return Ok(());
        }
        let mut dropped = std::collections::HashSet::new();
        for page in 1..=2000 {
            let path = format!("users/hidden/dropped?page={page}&limit=100");
            let reply = match self.api(&path, None).await {
                Ok(reply) => reply,
                Err(error @ (Failure::Retry(_) | Failure::Http(401))) => return Err(error),
                Err(_) => return Ok(()),
            };
            let Some(rows) = reply.data.as_array() else {
                return Ok(());
            };
            for row in rows {
                let Some(id) = row["show"]["ids"]["trakt"].as_u64().filter(|n| *n > 0) else {
                    return Ok(());
                };
                dropped.insert(format!("trakt:show:{id}"));
            }
            if page >= reply.pages {
                if reply.total.is_some_and(|total| total != dropped.len()) {
                    return Ok(());
                }
                self.db
                    .trakt_dropped(&account.owner, &feed.dropped_shows, &dropped)
                    .map_err(db_error)?;
                self.changed();
                feed.dropped_shows = dropped;
                feed.dropped_at = now();
                account.feed = serde_json::to_string(&feed).map_err(|_| Failure::Invalid)?;
                self.db
                    .trakt_cache(&account.owner, &account.feed, account.fetched)
                    .map_err(db_error)?;
                break;
            }
        }
        Ok(())
    }

    async fn recommended(
        &mut self,
        kind: MediaKind,
        cache: &[Media],
    ) -> Result<Vec<Media>, Failure> {
        let path = if kind == MediaKind::Movie {
            "movies"
        } else {
            "shows"
        };
        let result = self
            .api(
                &format!(
                    "recommendations/{path}?ignore_watched=true&limit=100&extended=full,images"
                ),
                None,
            )
            .await;
        match result {
            Ok(reply) if reply.data.is_array() => Ok(cards(reply.data.as_array().unwrap(), kind)),
            Err(Failure::Http(401)) => Err(Failure::Http(401)),
            Err(Failure::Retry(seconds)) => Err(Failure::Retry(seconds)),
            Err(Failure::Http(403 | 404 | 426)) => Ok(vec![]),
            _ => Ok(cache.iter().filter(|m| m.kind == kind).cloned().collect()),
        }
    }

    /// Publish the shelf before pagination or queued history uploads can delay it.
    pub(super) async fn recommendations(&mut self, a: &Account) -> Result<(), Failure> {
        let mut feed: Feed = serde_json::from_str(&a.feed).unwrap_or_default();
        let movies = self
            .recommended(MediaKind::Movie, &feed.recommendations)
            .await?;
        let shows = self
            .recommended(MediaKind::Series, &feed.recommendations)
            .await;
        let (shows, error) = match shows {
            Ok(shows) => (shows, None),
            Err(error) => (
                feed.recommendations
                    .iter()
                    .filter(|m| m.kind == MediaKind::Series)
                    .cloned()
                    .collect(),
                Some(error),
            ),
        };
        feed.recommendations = mix(movies, shows);
        let fetched = if feed.recommendations.is_empty() || error.is_some() {
            0
        } else {
            now()
        };
        self.db
            .trakt_cache(
                &a.owner,
                &serde_json::to_string(&feed).map_err(|_| Failure::Invalid)?,
                fetched,
            )
            .map_err(db_error)?;
        self.status(Status::Syncing);
        if let Some(error) = error {
            return Err(error);
        }
        Ok(())
    }

    pub(super) async fn next_episodes(&mut self, owner: &str) -> Result<(), Failure> {
        let a = self.db.trakt_account().map_err(db_error)?;
        if a.owner != owner || !a.connected {
            return Ok(());
        }
        let mut feed: Feed = serde_json::from_str(&a.feed).unwrap_or_default();
        feed.next.clear();
        let watched = self.db.trakt_marks().map_err(db_error)?.watched;
        for id in self.db.trakt_started().map_err(db_error)? {
            if feed.dropped_shows.contains(&id) {
                continue;
            }
            if feed.next.len() >= 12 {
                break;
            }
            if let Some(mut details) = self
                .metadata
                .get::<MediaDetails>(&format!("trakt:details:{id}"))
                && let Some(airings) = details.episode_airings
            {
                let media_id = MediaId::new(&id).map_err(|_| Failure::Invalid)?;
                if let Some((s, e)) = airings
                    .into_iter()
                    .filter(|a| a.season > 0 && a.number > 0 && a.first_aired_at <= now())
                    .map(|a| (a.season, a.number))
                    .filter(|&(s, e)| {
                        !watched.contains(&PlaybackTarget {
                            media_id: media_id.clone(),
                            episode: EpisodeKey::new(s, e).ok(),
                        })
                    })
                    .min()
                {
                    details
                        .media
                        .episodes
                        .retain(|ep| (ep.season, ep.number) == (s, e));
                    feed.next.push((details.media, s, e));
                    continue;
                }
            }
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
                return Ok(());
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
                && let Some(mut media) = stored_media(&self.db, &id)
            {
                if let Some(title) = episode["title"].as_str() {
                    media.episodes.push(Episode {
                        season: season as u16,
                        number: n as u16,
                        title: title.to_owned(),
                        description: String::new(),
                        runtime_minutes: None,
                        screenshot_url: None,
                    });
                }
                feed.next.push((media, season as u16, n as u16));
            }
            if feed.next.len() >= 12 {
                break;
            }
        }
        self.db
            .trakt_cache(
                owner,
                &serde_json::to_string(&feed).map_err(|_| Failure::Invalid)?,
                a.fetched,
            )
            .map_err(db_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recommendations_keep_rank_and_deduplicate_by_trakt_id() {
        let one = json!({"title":"Same","ids":{"trakt":1}});
        let two = json!({"title":"Same","ids":{"trakt":2}});
        let movies = cards(
            &[
                one.clone(),
                json!({"movie":one}),
                two,
                json!({"title":"No id"}),
            ],
            MediaKind::Movie,
        );
        let shows = cards(&[json!({"show":one})], MediaKind::Series);
        let data = mix(movies, shows);
        assert_eq!(
            data.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["trakt:movie:1", "trakt:show:1", "trakt:movie:2"]
        );
    }
}
