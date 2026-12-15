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
    if op.kind == "dismiss" {
        let collection = if kind == MediaKind::Movie {
            "movies"
        } else {
            "shows"
        };
        return Ok((format!("recommendations/{collection}/{id}"), Value::Null));
    }
    let path = match op.kind.as_str() {
        "rate" if op.percent == 0. => "sync/ratings/remove",
        "rate" => "sync/ratings",
        "drop" if kind == MediaKind::Series => "users/hidden/dropped",
        "undrop" if kind == MediaKind::Series => "users/hidden/dropped/remove",
        "add" => "sync/watchlist",
        "remove" => "sync/watchlist/remove",
        "unwatch" => "sync/history/remove",
        "watch" => "sync/history",
        _ => return Err(Failure::Invalid),
    };
    let mut item = json!({"ids":ids});
    if op.kind == "rate" && op.percent > 0. {
        item["rating"] = json!(op.percent as u8);
        item["rated_at"] = json!(time);
    }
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

// Full pages may carry a cached count. The short final page reports the
// actual count. Only accept that correction when it accounts for every row.
fn check_page(
    first: Option<usize>,
    current: Option<usize>,
    last: bool,
    received: usize,
) -> Result<(), Failure> {
    if last {
        if current.or(first).is_some_and(|count| count != received) {
            return Err(Failure::PageChanged);
        }
    } else if current != first {
        return Err(Failure::PageChanged);
    }
    Ok(())
}

impl Service {
    async fn pages(
        &mut self,
        path: &str,
        field: &str,
        boundary: Option<(usize, i64)>,
    ) -> Result<(Vec<Entry>, bool), Failure> {
        // Pages can be cached independently. Retry once with a different
        // page size, never combine offsets from two snapshots.
        match self.read_pages(path, field, boundary, 100).await {
            Err(Failure::PageChanged) => self.read_pages(path, field, None, 80).await,
            result => result,
        }
    }

    async fn read_pages(
        &mut self,
        path: &str,
        field: &str,
        boundary: Option<(usize, i64)>,
        limit: usize,
    ) -> Result<(Vec<Entry>, bool), Failure> {
        let mut rows = Vec::new();
        let extended = if field == "watched_at" {
            "images"
        } else {
            "full,images"
        };
        let mut ids = std::collections::HashSet::new();
        let mut total = None;
        let mut received = 0;
        let separator = if path.contains('?') { '&' } else { '?' };
        for page in 1..=2000 {
            let reply = self
                .api(
                    &format!("{path}{separator}page={page}&limit={limit}&extended={extended}"),
                    None,
                )
                .await?;
            let data = reply.data.as_array().ok_or(Failure::Invalid)?;
            if data.is_empty() && page < reply.pages {
                return Err(Failure::PageChanged);
            }
            if page == 1 {
                total = reply.total;
            }
            received += data.len();
            check_page(total, reply.total, page >= reply.pages, received)?;
            for row in data {
                if let Some(item) = entry(row, field) {
                    if !ids.insert(item.remote) {
                        return Err(Failure::PageChanged);
                    }
                    rows.push(item);
                } else if field == "watched_at" {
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
                    && now().saturating_sub(op.at) <= 90
                    && op.attempt.is_none()
                {
                    Box::pin(self.push(&owner, op)).await?;
                }
            }
        }
        Err(Failure::PageChanged)
    }
    async fn ratings(&mut self) -> Result<Vec<(String, u8, i64)>, Failure> {
        let mut ratings = Vec::new();
        for (collection, key) in [("movies", "movie"), ("shows", "show")] {
            for page in 1..=2000 {
                let reply = self
                    .api(
                        &format!("sync/ratings/{collection}?page={page}&limit=100"),
                        None,
                    )
                    .await?;
                for row in reply.data.as_array().ok_or(Failure::Invalid)? {
                    let id = row[key]["ids"]["trakt"]
                        .as_u64()
                        .filter(|v| *v > 0)
                        .ok_or(Failure::Invalid)?;
                    let score = row["rating"]
                        .as_u64()
                        .filter(|n| (1..=10).contains(n))
                        .ok_or(Failure::Invalid)?;
                    ratings.push((
                        format!("trakt:{key}:{id}"),
                        score as u8,
                        timestamp(&row["rated_at"]).ok_or(Failure::Invalid)?,
                    ));
                }
                if page >= reply.pages {
                    break;
                }
                if page == 2000 {
                    return Err(Failure::Invalid);
                }
            }
        }
        Ok(ratings)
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
        if a.options[0]
            && (old["resume_history"] == 1 || changed("watched_at") || changed("unwatched_at"))
        {
            let boundary = self.db.trakt_history_boundary(&a.owner).map_err(db_error)?;
            let (rows, append) = self
                .pages("sync/history", "watched_at", Some(boundary))
                .await?;
            // Never replace an existing history with a moving snapshot.
            if !append && boundary.0 > 0 && (rows.len() > 80 || boundary.0 > rows.len()) {
                let latest = self.api("sync/last_activities", None).await?.data;
                if ["movies", "episodes"].iter().any(|key| {
                    ["watched_at", "unwatched_at"]
                        .iter()
                        .any(|field| latest[*key][*field] != activities[*key][*field])
                }) {
                    return Err(Failure::PageChanged);
                }
            }
            changes.history = Some(rows);
            changes.append = append;
        }
        if a.options[1]
            && (old["resume_progress"] == 1 || changed("paused_at") || changed("watched_at"))
        {
            changes.playback = Some(self.pages("sync/playback", "paused_at", None).await?.0);
        }
        if a.options[3]
            && (old["resume_watchlist"] == 1
                || changed("watchlisted_at")
                || changed("watchlist_at")
                || old["watchlist"] != activities["watchlist"])
        {
            changes.list = Some(self.pages("sync/watchlist", "listed_at", None).await?.0);
        }
        // An unavailable ratings endpoint must not block playback or history sync.
        let mut ratings_current = true;
        if a.options[4]
            && (old["resume_ratings"] == 1
                || changed("rated_at")
                || changed("unrated_at")
                || old["kadr_ratings"] != true)
        {
            match self.ratings().await {
                Ok(snapshot) => changes.ratings = Some(snapshot),
                Err(error @ (Failure::Retry(_) | Failure::Http(401))) => return Err(error),
                Err(_) => ratings_current = false,
            }
        }
        let mut activities = activities;
        activities["kadr_ratings"] = json!(ratings_current);
        let dirty = changes.ratings.is_some()
            || changes.history.is_some()
            || changes.list.is_some()
            || changes.playback.is_some();
        self.db
            .trakt_apply(&a.owner, changes, &activities.to_string(), now())
            .map_err(db_error)?;
        if dirty {
            self.changed();
        }
        Ok(())
    }

    pub(super) async fn push(&mut self, owner: &str, mut op: Operation) -> Result<(), Failure> {
        if op.kind == "clear_playback" {
            // Playback IDs are unrelated to title and history IDs. Read the
            // complete snapshot before deleting to avoid shifting page offsets.
            let (rows, _) = self
                .pages("sync/playback/movies", "paused_at", None)
                .await?;
            for row in rows.into_iter().filter(|row| {
                row.media.id == op.target.media_id && row.at <= op.at && row.remote > 0
            }) {
                if !self
                    .db
                    .trakt_attempt(owner, op.id, now())
                    .map_err(db_error)?
                {
                    return Ok(());
                }
                match self
                    .api(&format!("sync/playback/{}", row.remote), Some(&Value::Null))
                    .await
                {
                    Ok(_) | Err(Failure::Http(404)) => {}
                    Err(error) => return Err(error),
                }
            }
            return self.db.trakt_ack(owner, &op, None).map_err(db_error);
        }
        if op.kind == "delete_play" {
            let mut id = self.db.removal_id(op.id).map_err(db_error)?;
            if id.is_none() {
                // History POSTs return counts. Only remove an exact match, never a whole title.
                let (kind, number) =
                    account::identity(op.target.media_id.as_str()).ok_or(Failure::Invalid)?;
                let collection = if kind == MediaKind::Movie {
                    "movies"
                } else {
                    "shows"
                };
                let start = iso(op.at.saturating_sub(1));
                let end = iso(op.at.saturating_add(1));
                let (rows, _) = self
                    .pages(
                        &format!(
                            "sync/history/{collection}/{number}?start_at={start}&end_at={end}"
                        ),
                        "watched_at",
                        None,
                    )
                    .await?;
                id = rows
                    .iter()
                    .find(|r| {
                        r.at == op.at
                            && r.episode == op.target.episode
                            && r.media.id == op.target.media_id
                    })
                    .map(|r| r.remote);
            }
            if let Some(id) = id {
                self.api("sync/history/remove", Some(&json!({"ids":[id]})))
                    .await?;
            }
            return self.db.trakt_ack(owner, &op, None).map_err(db_error);
        }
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
                Err(Failure::Http(404)) if op.kind == "dismiss" => {}
                Err(Failure::Http(409)) if op.kind == "stop" => remote = Some(-1),
                Err(err) => return Err(err),
            }
        }
        if matches!(op.kind.as_str(), "drop" | "undrop") {
            let account = self.db.trakt_account().map_err(db_error)?;
            if account.owner != owner || !account.connected {
                return Ok(());
            }
            let mut feed: feed::Feed = serde_json::from_str(&account.feed).unwrap_or_default();
            if op.kind == "drop" {
                feed.dropped_shows
                    .insert(op.target.media_id.as_str().to_owned());
            } else {
                feed.dropped_shows.remove(op.target.media_id.as_str());
            }
            self.db
                .trakt_cache(
                    owner,
                    &serde_json::to_string(&feed).map_err(|_| Failure::Invalid)?,
                    account.fetched,
                )
                .map_err(db_error)?;
        }
        self.db.trakt_ack(owner, &op, remote).map_err(db_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn final_count_can_correct_cached_history_totals_but_not_hide_missing_rows() {
        for limit in [50, 100] {
            for page in 1..=3800 / limit {
                assert!(check_page(Some(3810), Some(3810), false, page * limit).is_ok());
            }
            assert!(check_page(Some(3810), Some(3806), true, 3806).is_ok());
        }
        assert_eq!(
            check_page(Some(3810), Some(3806), false, 3700),
            Err(Failure::PageChanged)
        );
        assert!(check_page(Some(3810), Some(3806), true, 3805).is_err());
        assert!(check_page(Some(3810), Some(3810), true, 3806).is_err());
        assert!(check_page(Some(0), Some(0), true, 0).is_ok());
        assert!(check_page(None, None, true, 12).is_ok());
    }
    #[test]
    fn feedback_payload_uses_title_ids_and_original_rating_date() {
        let mut op = Operation {
            id: 1,
            kind: "rate".into(),
            at: 10,
            percent: 8.,
            attempt: None,
            target: PlaybackTarget {
                media_id: MediaId::new("trakt:show:56").unwrap(),
                episode: None,
            },
        };
        let (path, body) = payload(&op).unwrap();
        assert_eq!(path, "sync/ratings");
        assert_eq!(
            body["shows"][0],
            json!({"ids":{"trakt":56},"rating":8,"rated_at":iso(10)})
        );
        op.percent = 0.;
        let (path, body) = payload(&op).unwrap();
        assert_eq!(path, "sync/ratings/remove");
        assert_eq!(body, json!({"shows":[{"ids":{"trakt":56}}]}));
        for (kind, path) in [
            ("drop", "users/hidden/dropped"),
            ("undrop", "users/hidden/dropped/remove"),
        ] {
            op.kind = kind.into();
            assert_eq!(
                payload(&op).unwrap(),
                (path.into(), json!({"shows":[{"ids":{"trakt":56}}]}))
            );
        }
        op.kind = "dismiss".into();
        assert_eq!(
            payload(&op).unwrap(),
            ("recommendations/shows/56".into(), Value::Null)
        );
    }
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
