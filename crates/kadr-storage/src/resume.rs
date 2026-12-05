use rusqlite::{Connection, OptionalExtension, params};

use crate::{
    EpisodeKey, Error, MediaId, MediaRecord, PlaybackTarget, Result, Storage,
    models::validate_timestamp, snapshots::decode_target,
};

#[derive(Clone, Debug, PartialEq)]
pub struct ResumeItem {
    pub target: PlaybackTarget,
    pub media: Option<MediaRecord>,
    pub action: ResumeAction,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ResumeAction {
    Continue {
        position_seconds: f64,
        duration_seconds: Option<f64>,
    },
    NextEpisode,
}

pub(crate) fn migrate(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS resume_hidden (
             media_id TEXT PRIMARY KEY NOT NULL REFERENCES library(media_id) ON DELETE CASCADE
         ) STRICT;
         CREATE TABLE IF NOT EXISTS series_episodes (
             media_id TEXT NOT NULL REFERENCES media_records(media_id) ON DELETE CASCADE,
             season INTEGER NOT NULL CHECK(season BETWEEN 0 AND 65535),
             episode INTEGER NOT NULL CHECK(episode BETWEEN 1 AND 65535),
             PRIMARY KEY(media_id, season, episode)
         ) STRICT;
         CREATE TABLE IF NOT EXISTS resume_eof (
             media_id TEXT NOT NULL REFERENCES library(media_id) ON DELETE CASCADE,
             season INTEGER NOT NULL,
             episode INTEGER NOT NULL,
             finished_at INTEGER NOT NULL CHECK(finished_at >= 0),
             PRIMARY KEY(media_id, season, episode),
             CHECK ((season = -1 AND episode = -1)
                 OR (season BETWEEN 0 AND 65535 AND episode BETWEEN 1 AND 65535))
         ) STRICT;",
    )?;
    Ok(())
}

impl Storage {
    pub fn set_resume_hidden(&mut self, media_id: &MediaId, hidden: bool) -> Result<()> {
        self.connection.execute(
            if hidden {
                "INSERT INTO resume_hidden(media_id) VALUES (?1) ON CONFLICT DO NOTHING"
            } else {
                "DELETE FROM resume_hidden WHERE media_id = ?1"
            },
            [media_id.as_str()],
        )?;
        Ok(())
    }

    /// Record explicit EOF when the player has reported no usable position.
    /// The history from the successful launch remains the only open event.
    pub fn record_resume_eof(&mut self, target: &PlaybackTarget, finished_at: i64) -> Result<()> {
        target.validate()?;
        validate_timestamp(finished_at)?;
        let (season, episode) = target.sql_episode();
        self.connection.execute(
            "INSERT INTO resume_eof(media_id, season, episode, finished_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(media_id, season, episode) DO UPDATE SET finished_at = excluded.finished_at
             WHERE excluded.finished_at >= resume_eof.finished_at",
            params![target.media_id.as_str(), season, episode, finished_at],
        )?;
        Ok(())
    }

    pub fn media_episodes(&self, media_id: &MediaId) -> Result<Vec<EpisodeKey>> {
        let mut statement = self.connection.prepare(
            "SELECT season, episode FROM series_episodes WHERE media_id = ?1
             ORDER BY season, episode",
        )?;
        let mut rows = statement.query([media_id.as_str()])?;
        let mut episodes = Vec::new();
        while let Some(row) = rows.next()? {
            episodes.push(decode_episode(row.get(0)?, row.get(1)?)?);
        }
        Ok(episodes)
    }

    pub fn resume_items(&self, limit: u32) -> Result<Vec<ResumeItem>> {
        self.read_resume_items(None, limit)
    }

    pub fn resume_item(&self, media_id: &MediaId) -> Result<Option<ResumeItem>> {
        Ok(self.read_resume_items(Some(media_id), 1)?.pop())
    }

    fn read_resume_items(&self, media_id: Option<&MediaId>, limit: u32) -> Result<Vec<ResumeItem>> {
        if !(1..=1000).contains(&limit) {
            return Err(Error::InvalidInput("resume limit"));
        }
        let transaction = self.connection.unchecked_transaction()?;
        let mut items = Vec::new();
        {
            // Rank before checking eligibility. A completed latest episode or
            // film must never be replaced by an older unfinished view.
            let mut statement = transaction.prepare(
                "WITH activity AS (
                     SELECT media_id, season, episode, updated_at, completed,
                            position_seconds, duration_seconds
                     FROM playback_progress WHERE ?1 IS NULL OR media_id = ?1
                     UNION ALL
                     SELECT media_id, season, episode, finished_at, 1, NULL, NULL
                     FROM resume_eof WHERE ?1 IS NULL OR media_id = ?1
                 ), ranked AS (
                     SELECT a.*, h.opened_at, ROW_NUMBER() OVER (
                         PARTITION BY a.media_id
                         ORDER BY a.updated_at DESC, h.opened_at DESC, a.season DESC,
                                  a.episode DESC, a.completed DESC
                     ) AS rank
                     FROM activity AS a
                     LEFT JOIN target_history AS h USING (media_id, season, episode)
                     WHERE NOT EXISTS (SELECT 1 FROM resume_hidden WHERE media_id = a.media_id)
                 )
                 SELECT media_id, season, episode, completed, position_seconds, duration_seconds
                 FROM ranked WHERE rank = 1
                 ORDER BY updated_at DESC, opened_at DESC, media_id",
            )?;
            let mut rows = statement.query([media_id.map(MediaId::as_str)])?;
            while items.len() < limit as usize {
                let Some(row) = rows.next()? else {
                    break;
                };
                let media_id = MediaId::new(row.get::<_, String>(0)?)
                    .map_err(|_| Error::CorruptData("media ID"))?;
                let PlaybackTarget { media_id, episode } =
                    decode_target(media_id, row.get(1)?, row.get(2)?)?;
                let completed: bool = row.get(3)?;
                let position: Option<f64> = row.get(4)?;
                let duration: Option<f64> = row.get(5)?;
                let (episode, action) = if completed {
                    let Some(current) = episode.filter(|key| key.season > 0) else {
                        continue;
                    };
                    let Some(next) = next_episode(&transaction, &media_id, current)? else {
                        continue;
                    };
                    (Some(next), ResumeAction::NextEpisode)
                } else if let Some(position) = position.filter(|&position| {
                    position >= 1.0 && duration.is_none_or(|duration| position < duration)
                }) {
                    (
                        episode,
                        ResumeAction::Continue {
                            position_seconds: position,
                            duration_seconds: duration,
                        },
                    )
                } else {
                    continue;
                };
                let media = self.media_record(&media_id)?;
                items.push(ResumeItem {
                    target: PlaybackTarget { media_id, episode },
                    media,
                    action,
                });
            }
        }
        transaction.commit()?;
        Ok(items)
    }
}

fn next_episode(
    connection: &Connection,
    media_id: &MediaId,
    current: EpisodeKey,
) -> Result<Option<EpisodeKey>> {
    let next = connection
        .query_row(
            "SELECT season, episode FROM series_episodes WHERE media_id = ?1
                 AND (season, episode) > (?2, ?3)
             ORDER BY season, episode LIMIT 1",
            params![media_id.as_str(), current.season, current.episode],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    next.map(|(season, episode)| decode_episode(season, episode))
        .transpose()
}

fn decode_episode(season: u16, episode: u16) -> Result<EpisodeKey> {
    EpisodeKey::new(season, episode).map_err(|_| Error::CorruptData("episode"))
}
