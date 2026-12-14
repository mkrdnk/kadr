use super::*;

fn entry(row: &Value, field: &str) -> Option<Entry> {
    let (kind, key) = match row["type"].as_str()? {
        "movie" => (MediaKind::Movie, "movie"),
        "episode" | "show" => (MediaKind::Series, "show"),
        _ => return None,
    };
    let media = media_record(&account::media(&row[key], kind)?)?;
    let episode = if row["type"] == "episode" {
        Some(
            EpisodeKey::new(
                row["episode"]["season"].as_u64()?.try_into().ok()?,
                row["episode"]["number"].as_u64()?.try_into().ok()?,
            )
            .ok()?,
        )
    } else {
        None
    };
    let progress = if field == "paused_at" {
        let minutes = if episode.is_some() {
            row["episode"]["runtime"].as_f64()
        } else {
            None
        }
        .or_else(|| row[key]["runtime"].as_f64())?;
        let percent = row["progress"].as_f64()?;
        if !(0.0..100.0).contains(&percent) || !(1.0..=1440.0).contains(&minutes) {
            return None;
        }
        Some((minutes * 60. * percent / 100., minutes * 60.))
    } else {
        None
    };
    Some(Entry {
        media,
        episode,
        at: timestamp(&row[field])?,
        remote: row["id"].as_i64()?,
        progress,
    })
}

fn payload(op: &Operation) -> Result<(String, Value), Failure> {
    let (kind, id) = account::identity(op.target.media_id.as_str()).ok_or(Failure::Invalid)?;
    let ids = json!({"trakt":id});
    let time = iso(op.at);
    if matches!(op.kind.as_str(), "start" | "pause" | "stop") {
        let mut data = match (kind, op.target.episode) {
            (MediaKind::Movie, None) => json!({"movie":{"ids":ids}}),
            (MediaKind::Series, Some(ep)) => {
                json!({"show":{"ids":ids},"episode":{"season":ep.season,"number":ep.episode}})
            }
            _ => return Err(Failure::Invalid),
        };
        data["progress"] = json!(op.percent);
        return Ok((format!("scrobble/{}", op.kind), data));
    }
    let path = match op.kind.as_str() {
        "add" => "sync/watchlist",
        "remove" => "sync/watchlist/remove",
        "unwatch" => "sync/history/remove",
        "watch" => "sync/history",
        _ => return Err(Failure::Invalid),
    };
    let mut item = json!({"ids":ids});
    if let Some(ep) = op.target.episode {
        item["seasons"] = json!([{"number":ep.season,"episodes":[{"number":ep.episode}]}]);
        if op.kind == "watch" {
            item["seasons"][0]["episodes"][0]["watched_at"] = json!(time);
        }
    } else if op.kind == "watch" {
        item["watched_at"] = json!(time);
    }
    let data = if kind == MediaKind::Movie {
        json!({"movies":[item]})
    } else {
        json!({"shows":[item]})
    };
    Ok((path.into(), data))
}

impl Service {
    async fn pages(
        &mut self,
        path: &str,
        field: &str,
        boundary: Option<(usize, i64)>,
    ) -> Result<(Vec<Entry>, bool), Failure> {
        let mut rows = Vec::new();
        let extended = if field == "watched_at" {
            "images"
        } else {
            "full,images"
        };
        let mut ids = std::collections::HashSet::new();
        let mut total = None;
        for page in 1..=2000 {
            let reply = self
                .api(
                    &format!("{path}?page={page}&limit=100&extended={extended}"),
                    None,
                )
                .await?;
            let data = reply.data.as_array().ok_or(Failure::Invalid)?;
            if data.is_empty() && page < reply.pages {
                return Err(Failure::Invalid);
            }
            if page == 1 {
                total = reply.total;
            }
            if total != reply.total {
                return Err(Failure::Invalid);
            }
            for row in data {
                if let Some(item) = entry(row, field) {
                    if !ids.insert(item.remote) {
                        return Err(Failure::Invalid);
                    }
                    rows.push(item);
                } else if field == "watched_at"
                    && matches!(row["type"].as_str(), Some("episode" | "movie"))
                {
                    return Err(Failure::Invalid);
                }
            }
            if page >= reply.pages {
                return Ok((rows, false));
            }
            // Newly assigned history IDs increase independently of watched_at.
            // Backdated entries or deletions require a complete reconciliation.
            if let (Some((known, last)), Some(total)) = (boundary, total)
                && total > known
                && last > 0
                && ids.contains(&last)
                && ids.iter().filter(|&&id| id > last).count() == total - known
            {
                return Ok((rows, true));
            }
            if field == "watched_at"
                && let Some(tokens) = &self.tokens
            {
                let owner = tokens.owner.clone();
                if let Some(op) = self.db.trakt_pending(&owner).map_err(db_error)?
                    && matches!(op.kind.as_str(), "start" | "pause")
                {
                    self.push(&owner, op).await?;
                }
            }
        }
        Err(Failure::Invalid)
    }
    pub(super) async fn pull(&mut self, a: &Account) -> Result<(), Failure> {
        let activities = self.api("sync/last_activities", None).await?.data;
        if !activities["all"].is_string() {
            return Err(Failure::Invalid);
        }
        let old: Value = serde_json::from_str(&a.activities).unwrap_or_default();
        let changed = |field: &str| {
            old.is_null()
                || ["movies", "episodes", "shows", "seasons"]
                    .iter()
                    .any(|key| activities[*key][field] != old[*key][field])
        };
        let mut changes = Changes::default();
        if changed("watched_at") || changed("unwatched_at") {
            let boundary = self.db.trakt_history_boundary(&a.owner).map_err(db_error)?;
            let (rows, append) = self
                .pages("sync/history", "watched_at", Some(boundary))
                .await?;
            changes.history = Some(rows);
            changes.append = append;
        }
        if changed("paused_at") || changed("watched_at") {
            changes.playback = Some(self.pages("sync/playback", "paused_at", None).await?.0);
        }
        if changed("watchlisted_at")
            || changed("watchlist_at")
            || old["watchlist"] != activities["watchlist"]
        {
            changes.list = Some(self.pages("sync/watchlist", "listed_at", None).await?.0);
        }
        let dirty =
            changes.history.is_some() || changes.list.is_some() || changes.playback.is_some();
        self.db
            .trakt_apply(&a.owner, changes, &activities.to_string(), now())
            .map_err(db_error)?;
        if dirty {
            self.changed();
        }
        Ok(())
    }

    pub(super) async fn push(&mut self, owner: &str, mut op: Operation) -> Result<(), Failure> {
        let mut remote = None;
        let complete = op.kind == "watch" || op.kind == "stop" && op.percent >= 80.;
        if complete {
            remote = self.db.trakt_remote(owner, &op).map_err(db_error)?;
            if remote.is_none()
                && let Some(sent) = op.attempt
            {
                // A lost POST response is ambiguous. Reconcile this title before replaying.
                let (kind, id) =
                    account::identity(op.target.media_id.as_str()).ok_or(Failure::Invalid)?;
                let path = if kind == MediaKind::Movie {
                    "movies"
                } else {
                    "shows"
                };
                let start = iso(op.at.saturating_sub(2));
                let end = iso(sent + 60);
                let reply = self
                    .api(
                        &format!(
                            "sync/history/{path}/{id}?start_at={start}&end_at={end}&limit=100"
                        ),
                        None,
                    )
                    .await?;
                let rows = reply.data.as_array().ok_or(Failure::Invalid)?;
                remote = rows
                    .iter()
                    .filter_map(|r| entry(r, "watched_at"))
                    .find(|r| {
                        r.episode == op.target.episode
                            && (r.at == op.at || op.kind == "stop" && (r.at - sent).abs() <= 60)
                    })
                    .map(|r| r.remote);
                if remote.is_none() && reply.pages > 1 {
                    return Err(Failure::Invalid);
                }
            }
            if op.kind == "stop" && now() - op.at > 90 {
                op.kind = "watch".into();
            }
        } else if matches!(op.kind.as_str(), "pause" | "stop" | "start") {
            if self.db.trakt_newer(&op).map_err(db_error)? {
                return self.db.trakt_ack(owner, &op, None).map_err(db_error);
            }
            if op.kind == "start" && now() - op.at > 90 {
                op.kind = "pause".into();
            }
        }
        if remote.is_none() {
            let (path, body) = payload(&op)?;
            if !self
                .db
                .trakt_attempt(owner, op.id, now())
                .map_err(db_error)?
            {
                return Ok(());
            }
            match self.api(&path, Some(&body)).await {
                Ok(reply) => {
                    if reply.data["not_found"].as_object().is_some_and(|o| {
                        o.values()
                            .any(|v| v.as_array().is_some_and(|a| !a.is_empty()))
                    }) {
                        return Err(Failure::Http(404));
                    }
                    if complete && reply.data["action"] == "pause" {
                        self.db.trakt_paused(owner, &op).map_err(db_error)?;
                        self.changed();
                        return Ok(());
                    }
                    if complete {
                        remote = Some(reply.data["id"].as_i64().unwrap_or(-1));
                    }
                }
                Err(Failure::Http(409)) if op.kind == "stop" => remote = Some(-1),
                Err(err) => return Err(err),
            }
        }
        self.db.trakt_ack(owner, &op, remote).map_err(db_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_episode_identity_and_actual_percentage() {
        let op = Operation {
            id: 1,
            kind: "pause".into(),
            at: 10,
            percent: 37.5,
            attempt: None,
            target: PlaybackTarget {
                media_id: MediaId::new("trakt:show:56").unwrap(),
                episode: Some(EpisodeKey::new(1, 2).unwrap()),
            },
        };
        let (path, data) = payload(&op).unwrap();
        assert_eq!(path, "scrobble/pause");
        assert_eq!(data["show"]["ids"]["trakt"], 56);
        assert_eq!(data["episode"]["number"], 2);
        assert_eq!(data["progress"], 37.5);
    }
    #[test]
    fn runtime_maps_to_resume_seconds() {
        let row = json!({"id":8,"type":"movie","movie":{"title":"A","ids":{"trakt":3},"runtime":90},"progress":50,"paused_at":"2026-01-01T10:00:00Z"});
        assert_eq!(
            entry(&row, "paused_at").unwrap().progress,
            Some((2700., 5400.))
        );
    }
}
