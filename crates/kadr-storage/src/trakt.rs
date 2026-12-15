//! Per-account play events and outbox. target_history remains the latest open
//! per target, playback_progress remains the single source for resume positions.
use crate::{EpisodeKey, Error, MediaId, MediaRecord, PlaybackTarget, Result, Storage};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::collections::HashSet;

pub(crate) fn migrate(c: &Connection) -> Result<()> {
    c.execute_batch("
 CREATE TABLE IF NOT EXISTS trakt_session(singleton INTEGER PRIMARY KEY, owner TEXT NOT NULL, connected INTEGER NOT NULL);
 INSERT OR IGNORE INTO trakt_session VALUES(1,'',0);
 CREATE TABLE IF NOT EXISTS trakt_accounts(owner TEXT PRIMARY KEY, name TEXT, avatar TEXT, activities TEXT, synced INTEGER, feed TEXT, fetched INTEGER);
 CREATE TABLE IF NOT EXISTS plays(owner TEXT,media_id TEXT,season INTEGER,episode INTEGER,at INTEGER,remote INTEGER,
 PRIMARY KEY(owner,media_id,season,episode,at));
 CREATE TABLE IF NOT EXISTS watchlist(owner TEXT,media_id TEXT, synced INTEGER DEFAULT 0, PRIMARY KEY(owner,media_id));
 CREATE TABLE IF NOT EXISTS trakt_queue(id INTEGER PRIMARY KEY AUTOINCREMENT,owner TEXT,media_id TEXT,season INTEGER,episode INTEGER,kind TEXT,at INTEGER,percent REAL,attempt INTEGER, retry INTEGER DEFAULT 0);
 CREATE INDEX IF NOT EXISTS pending_target ON trakt_queue(owner,media_id,season,episode,kind);

 ")?;
    for table in ARCHIVE {
        c.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS archived_{table} AS SELECT '' owner,* FROM {table} WHERE 0;"
        ))?;
    }
    Ok(())
}

const ENABLED_OPERATION: &str = "CASE kind
   WHEN 'clear_playback' THEN progress
   WHEN 'rate' THEN ratings WHEN 'dismiss' THEN recommendations
   WHEN 'add' THEN watchlist WHEN 'remove' THEN watchlist
   WHEN 'start' THEN progress AND scrobble WHEN 'pause' THEN progress
   WHEN 'stop' THEN CASE WHEN percent>=80 THEN history ELSE progress END
   ELSE history END";

const ARCHIVE: [&str; 4] = [
    "target_history",
    "playback_progress",
    "resume_hidden",
    "resume_eof",
];

#[derive(Default, Debug)]
pub struct Account {
    pub options: [bool; 6],
    pub owner: String,
    pub connected: bool,
    pub name: String,
    pub avatar: String,
    pub activities: String,
    pub synced: i64,
    pub feed: String,
    pub fetched: i64,
}

#[derive(Default)]
pub struct Marks {
    pub ratings: std::collections::HashMap<String, u8>,
    pub dismissed: HashSet<String>,
    pub watched: HashSet<PlaybackTarget>,
    pub listed: HashSet<MediaId>,
}

pub struct Operation {
    pub id: i64,
    pub target: PlaybackTarget,
    pub kind: String,
    pub at: i64,
    pub percent: f64,
    pub attempt: Option<i64>,
}

pub struct Entry {
    pub media: MediaRecord,
    pub episode: Option<EpisodeKey>,
    pub at: i64,
    pub remote: i64,
    pub progress: Option<(f64, f64)>,
}

#[derive(Default)]
pub struct Changes {
    pub ratings: Option<Vec<(String, u8, i64)>>,
    pub history: Option<Vec<Entry>>,
    /// Only true when the page overlap proves the suffix is already local.
    pub append: bool,
    pub playback: Option<Vec<Entry>>,
    pub list: Option<Vec<Entry>>,
}

fn target(row: &rusqlite::Row<'_>) -> Result<PlaybackTarget> {
    crate::snapshots::decode_target(
        MediaId::new(row.get::<_, String>(0)?)?,
        row.get(1)?,
        row.get(2)?,
    )
}

fn rebuild_history(c: &Connection) -> Result<()> {
    c.execute_batch("
 DELETE FROM target_history WHERE source_id='trakt:history';
 INSERT INTO target_history(media_id,season,episode,opened_at,source_id)
 SELECT media_id,season,episode,MAX(at),'trakt:history' FROM plays JOIN trakt_session USING(owner)
 GROUP BY media_id,season,episode
 ON CONFLICT(media_id,season,episode) DO NOTHING;
 UPDATE library SET (last_opened_at,last_source_id)=(SELECT opened_at,source_id FROM target_history h WHERE h.media_id=library.media_id ORDER BY opened_at DESC LIMIT 1)
 WHERE media_id LIKE 'trakt:%';")?;
    Ok(())
}

/// Recover pre-integration plays from measurements, never from a file open.
/// The player may have stored its final position just before recording a stop.
/// Prefer that stop's timestamp and keep genuine later rewatches separate.
pub(crate) fn recover_plays(c: &Connection) -> Result<()> {
    c.execute_batch(
        "
        INSERT OR IGNORE INTO plays(owner,media_id,season,episode,at,remote)
        SELECT session.owner,p.media_id,p.season,p.episode,p.updated_at,NULL
        FROM playback_progress p CROSS JOIN trakt_session session
        WHERE p.source_id!='trakt:progress' AND p.origin IN ('kadr','mpv')
          AND (p.completed OR (p.duration_seconds>0 AND p.position_seconds>=0.8*p.duration_seconds))
          AND ((p.season=-1 AND p.media_id LIKE 'trakt:movie:%')
            OR (p.season>=0 AND p.media_id LIKE 'trakt:show:%'))
          AND NOT EXISTS (
            SELECT 1 FROM plays v WHERE v.owner=session.owner AND v.media_id=p.media_id
              AND v.season=p.season AND v.episode=p.episode AND v.at>=p.updated_at
          );",
    )?;
    if c.query_row("SELECT connected FROM trakt_session", [], |row| {
        row.get::<_, bool>(0)
    })? {
        reconcile_completed(c)?;
    }
    Ok(())
}

fn reconcile_completed(c: &Connection) -> Result<()> {
    c.execute_batch(
        "
        UPDATE playback_progress AS p SET completed=1
        WHERE NOT completed AND EXISTS (
            SELECT 1 FROM plays v JOIN trakt_session USING(owner)
            WHERE v.media_id=p.media_id AND v.season=p.season
              AND v.episode=p.episode AND v.at>=p.updated_at
        );
        DELETE FROM trakt_queue AS q
        WHERE q.owner=(SELECT owner FROM trakt_session) AND q.kind='pause' AND EXISTS (
            SELECT 1 FROM plays v WHERE v.owner=q.owner AND v.media_id=q.media_id
              AND v.season=q.season AND v.episode=q.episode AND v.at>=q.at
        );",
    )?;
    Ok(())
}

const LOCAL_PLAYS: &str = "
    FROM plays p JOIN trakt_session USING(owner)
    WHERE connected AND remote IS NULL AND NOT EXISTS (
        SELECT 1 FROM trakt_queue q WHERE q.owner=p.owner AND q.media_id=p.media_id
          AND q.season=p.season AND q.episode=p.episode AND q.at=p.at
          AND q.kind IN ('watch','stop')
    )";

fn enqueue_history(c: &Connection) -> Result<usize> {
    Ok(c.execute(
        &format!(
            "INSERT INTO trakt_queue(owner,media_id,season,episode,kind,at,percent)
        SELECT owner,media_id,season,episode,'watch',at,100 {LOCAL_PLAYS}
        ORDER BY at"
        ),
        [],
    )?)
}

impl Storage {
    pub fn trakt_local_plays(&self) -> Result<u32> {
        Ok(self
            .connection
            .query_row(&format!("SELECT count(*) {LOCAL_PLAYS}"), [], |r| r.get(0))?)
    }

    /// Explicit opt-in after an import-only sign-in. Persist before any network I/O.
    pub fn trakt_merge_history(&mut self) -> Result<usize> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let added = enqueue_history(&tx)?;
        tx.commit()?;
        Ok(added)
    }

    pub fn trakt_option(&mut self, index: usize, value: bool) -> Result<()> {
        let field = [
            "history",
            "progress",
            "scrobble",
            "watchlist",
            "ratings",
            "recommendations",
        ]
        .get(index)
        .ok_or(Error::InvalidInput("Trakt setting"))?;
        let tx = self.connection.transaction()?;
        tx.execute(&format!("UPDATE trakt_options SET {field}=?"), [value])?;
        // Reconcile just the resumed category, even if its activity timestamp hasn't changed.
        if value {
            tx.execute("UPDATE trakt_accounts SET activities=json_set(CASE WHEN json_valid(activities) THEN activities ELSE '{}' END,?1,1) WHERE activities IS NOT NULL AND activities!=''",[format!("$.resume_{field}")])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn trakt_account(&self) -> Result<Account> {
        let options = self.connection.query_row(
            "SELECT history,progress,scrobble,watchlist,ratings,recommendations FROM trakt_options",
            [],
            |r| {
                Ok([
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ])
            },
        )?;
        Ok(self.connection.query_row("SELECT owner,connected,ifnull(name,''),ifnull(avatar,''),ifnull(activities,''),ifnull(synced,0),ifnull(feed,''),ifnull(fetched,0) FROM trakt_session LEFT JOIN trakt_accounts USING(owner)",[],|r|Ok(Account{options,owner:r.get(0)?,connected:r.get(1)?,name:r.get(2)?,avatar:r.get(3)?,activities:r.get(4)?,synced:r.get(5)?,feed:r.get(6)?,fetched:r.get(7)?}))?)
    }
    pub fn trakt_connected(&self) -> bool {
        self.connection
            .query_row("SELECT connected FROM trakt_session", [], |row| row.get(0))
            .unwrap_or(false)
    }
    pub fn trakt_disconnect(&self) -> Result<()> {
        self.connection
            .execute("UPDATE trakt_session SET connected=0", [])?;
        Ok(())
    }
    pub fn trakt_connect(
        &mut self,
        owner: &str,
        name: &str,
        avatar: &str,
        merge: bool,
    ) -> Result<()> {
        if owner.is_empty() {
            return Err(Error::InvalidInput("Trakt account"));
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old: String = tx.query_row("SELECT owner FROM trakt_session", [], |r| r.get(0))?;
        if old.is_empty()
            || (old == owner
                && !tx.query_row("SELECT connected FROM trakt_session", [], |r| {
                    r.get::<_, bool>(0)
                })?)
        {
            recover_plays(&tx)?;
        }
        if old.is_empty() {
            for table in ["plays", "watchlist", "trakt_ratings"] {
                tx.execute(
                    &format!("UPDATE {table} SET owner=? WHERE owner=''"),
                    [owner],
                )?;
            }
        } else if old != owner {
            for table in ARCHIVE {
                let columns: String = tx.query_row(
                    &format!("SELECT group_concat(name) FROM pragma_table_info('{table}')"),
                    [],
                    |r| r.get(0),
                )?;
                tx.execute(&format!("INSERT INTO archived_{table} SELECT ?,* FROM {table} WHERE media_id LIKE 'trakt:%'"),[&old])?;
                tx.execute(
                    &format!("DELETE FROM {table} WHERE media_id LIKE 'trakt:%'"),
                    [],
                )?;
                tx.execute(&format!("INSERT OR IGNORE INTO library(media_id,favorite) SELECT media_id,0 FROM archived_{table} WHERE owner=?"),[owner])?;
                tx.execute(
                    &format!(
                        "INSERT INTO {table} SELECT {columns} FROM archived_{table} WHERE owner=?"
                    ),
                    [owner],
                )?;
                tx.execute(
                    &format!("DELETE FROM archived_{table} WHERE owner=?"),
                    [owner],
                )?;
            }
        }
        tx.execute("UPDATE trakt_session SET owner=?,connected=1", [owner])?;
        reconcile_completed(&tx)?;
        if merge {
            enqueue_history(&tx)?;
            if old.is_empty() {
                tx.execute(
                    "INSERT INTO trakt_queue(owner,media_id,season,episode,kind,at,percent)
                    SELECT owner,media_id,-1,-1,'rate',at,score FROM trakt_ratings WHERE owner=?",
                    [owner],
                )?;
                tx.execute("INSERT INTO trakt_queue(owner,media_id,season,episode,kind,at,percent)
                    SELECT ?,media_id,season,episode,'pause',updated_at,position_seconds*100/duration_seconds
                    FROM playback_progress WHERE ((media_id LIKE 'trakt:movie:%' AND season=-1)
                      OR (media_id LIKE 'trakt:show:%' AND season>=0))
                      AND origin IN ('kadr','mpv') AND NOT completed AND duration_seconds>0 AND position_seconds>0
                      AND NOT EXISTS(SELECT 1 FROM resume_hidden h WHERE h.media_id=playback_progress.media_id)",[owner])?;
                tx.execute(
                    "INSERT INTO trakt_queue(owner,media_id,season,episode,kind,at,percent)
                    SELECT owner,media_id,-1,-1,'add',unixepoch(),0 FROM watchlist WHERE owner=?",
                    [owner],
                )?;
            }
        }
        tx.execute("INSERT INTO trakt_accounts(owner,name,avatar) VALUES(?,?,?) ON CONFLICT(owner) DO UPDATE SET name=excluded.name,avatar=excluded.avatar",[owner,name,avatar])?;
        rebuild_history(&tx)?;
        tx.commit()?;
        Ok(())
    }
    pub fn trakt_marks(&self) -> Result<Marks> {
        let mut marks = Marks::default();
        let mut q = self.connection.prepare(
            "SELECT DISTINCT media_id,season,episode FROM plays JOIN trakt_session USING(owner)",
        )?;
        let mut rows = q.query([])?;
        while let Some(row) = rows.next()? {
            marks.watched.insert(target(row)?);
        }
        let mut q = self
            .connection
            .prepare("SELECT media_id FROM watchlist JOIN trakt_session USING(owner)")?;
        for id in q.query_map([], |r| r.get::<_, String>(0))? {
            marks.listed.insert(MediaId::new(id?)?);
        }
        let mut ratings = self
            .connection
            .prepare("SELECT media_id,score FROM trakt_ratings JOIN trakt_session USING(owner)")?;
        marks.ratings = ratings
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut hidden = self
            .connection
            .prepare("SELECT media_id FROM trakt_dismissed JOIN trakt_session USING(owner)")?;
        marks.dismissed = hidden
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(marks)
    }
    pub fn trakt_change(
        &mut self,
        targets: &[PlaybackTarget],
        kind: &str,
        at: i64,
        percent: f64,
    ) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (history, progress, scrobble): (bool, bool, bool) = tx.query_row(
            "SELECT history,progress,scrobble FROM trakt_options",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        for t in targets {
            t.validate()?;
            let (s, e) = t.sql_episode();
            let m = t.media_id.as_str();
            if !m.starts_with("trakt:") {
                continue;
            }
            if matches!(kind, "rate" | "dismiss") {
                if t.episode.is_some() {
                    return Err(Error::InvalidInput("Trakt title"));
                }
                if kind == "rate" {
                    if !(0.0..=10.).contains(&percent) || percent.fract() != 0. {
                        return Err(Error::InvalidInput("rating"));
                    }
                    tx.execute("DELETE FROM trakt_ratings WHERE owner=(SELECT owner FROM trakt_session) AND media_id=?",[m])?;
                    if percent > 0. {
                        tx.execute(
                            "INSERT INTO trakt_ratings(owner,media_id,score,at) SELECT owner,?,?,? FROM trakt_session",
                            params![m, percent, at],
                        )?;
                    }
                } else {
                    tx.execute("INSERT OR IGNORE INTO trakt_dismissed SELECT owner,? FROM trakt_session WHERE connected",[m])?;
                }
                tx.execute("DELETE FROM trakt_queue WHERE owner=(SELECT owner FROM trakt_session) AND media_id=? AND kind=?",params![m,kind])?;
                tx.execute("INSERT INTO trakt_queue(owner,media_id,season,episode,kind,at,percent) SELECT owner,?,-1,-1,?,?,? FROM trakt_session WHERE connected",params![m,kind,at,percent])?;
                continue;
            }
            tx.execute(
                "INSERT OR IGNORE INTO library(media_id,favorite) VALUES(?,0)",
                [m],
            )?;
            match kind {
                "watch" | "stop" if percent >= 80. => {
                    tx.execute("INSERT OR IGNORE INTO plays SELECT owner,?1,?2,?3,?4,NULL FROM trakt_session",params![m,s,e,at])?;
                    tx.execute("UPDATE playback_progress SET completed=1 WHERE media_id=? AND season=? AND episode=? AND (EXISTS(SELECT 1 FROM trakt_session WHERE connected) OR ?='watch')",params![m,s,e,kind])?;
                    tx.execute("INSERT INTO target_history(media_id,season,episode,source_id,opened_at) VALUES(?,?,?,'trakt:history',?) ON CONFLICT(media_id,season,episode) DO UPDATE SET opened_at=excluded.opened_at",params![m,s,e,at])?;
                    tx.execute("UPDATE library SET last_opened_at=?,last_source_id=ifnull(last_source_id,'trakt:history') WHERE media_id=?",params![at,m])?;
                    if s < 0 {
                        tx.execute("DELETE FROM watchlist WHERE owner=(SELECT owner FROM trakt_session) AND media_id=?",[m])?;
                    }
                }
                "unwatch" => {
                    tx.execute("DELETE FROM plays WHERE owner=(SELECT owner FROM trakt_session) AND media_id=? AND season=? AND episode=?",params![m,s,e])?;
                    for table in ["playback_progress", "resume_eof", "target_history"] {
                        tx.execute(
                            &format!(
                                "DELETE FROM {table} WHERE media_id=? AND season=? AND episode=?"
                            ),
                            params![m, s, e],
                        )?;
                    }
                }
                "add" => {
                    tx.execute(
                        "INSERT OR IGNORE INTO watchlist(owner,media_id) SELECT owner,? FROM trakt_session",
                        [m],
                    )?;
                }
                "remove" => {
                    tx.execute("DELETE FROM watchlist WHERE owner=(SELECT owner FROM trakt_session) AND media_id=?",[m])?;
                }
                "start" | "pause" | "stop" => {
                    if tx
                        .prepare_cached("SELECT 1 FROM resume_hidden WHERE media_id=?")?
                        .exists([m])?
                    {
                        continue;
                    }
                }
                _ => return Err(Error::InvalidInput("Trakt action")),
            }
            let superseded = match kind {
                "unwatch" => Some("'watch','start','pause','stop'"),
                "add" | "remove" => Some("'add','remove'"),
                "start" | "pause" | "stop" => Some("'start','pause'"),
                _ => None,
            };
            if let Some(kinds) = superseded {
                tx.execute(&format!("DELETE FROM trakt_queue WHERE owner=(SELECT owner FROM trakt_session) AND media_id=? AND season=? AND episode=? AND kind IN ({kinds})"),params![m,s,e])?;
            }
            let outbound = match kind {
                "start" if !scrobble || !progress => continue,
                "stop" if percent >= 80. && !history => continue,
                "stop" if percent >= 80. && (!scrobble || !progress) => "watch",
                "stop" | "pause" if !progress => continue,
                "stop" if !scrobble || !history => "pause",
                _ => kind,
            };
            tx.execute("INSERT INTO trakt_queue(owner,media_id,season,episode,kind,at,percent) SELECT owner,?,?,?,?,?,? FROM trakt_session WHERE connected",params![m,s,e,outbound,at,percent])?;
        }
        if kind == "unwatch" {
            rebuild_history(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }
    /// Only enabled operations from the current account affect sync status.
    pub fn trakt_deferred(&self, owner: &str) -> Result<Option<String>> {
        Ok(self
            .connection
            .query_row(
                &format!(
                    "SELECT kind FROM trakt_queue JOIN trakt_session USING(owner)
                CROSS JOIN trakt_options WHERE connected AND owner=? AND retry>unixepoch()
                AND ({ENABLED_OPERATION}) ORDER BY retry LIMIT 1"
                ),
                [owner],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn trakt_pending(&self, owner: &str) -> Result<Option<Operation>> {
        let mut q=self.connection.prepare(&format!("SELECT media_id,season,episode,id,
 CASE WHEN kind='stop' AND percent>=80 AND (NOT scrobble OR NOT progress) THEN 'watch'
 WHEN kind='stop' AND percent<80 AND (NOT scrobble OR NOT history) THEN 'pause' ELSE kind END,
 at,percent,attempt FROM trakt_queue JOIN trakt_session USING(owner)
 CROSS JOIN trakt_options
 WHERE owner=? AND connected AND retry<=unixepoch()
 AND ({ENABLED_OPERATION})
 AND NOT EXISTS(SELECT 1 FROM trakt_queue prior WHERE prior.owner=trakt_queue.owner AND prior.media_id=trakt_queue.media_id
 AND prior.season=trakt_queue.season AND prior.episode=trakt_queue.episode AND prior.id<trakt_queue.id
 AND (prior.kind IN ('start','pause','stop'))=(trakt_queue.kind IN ('start','pause','stop'))
 AND (prior.kind IN ('add','remove'))=(trakt_queue.kind IN ('add','remove'))
 AND (prior.kind='rate')=(trakt_queue.kind='rate')
 AND (prior.kind='dismiss')=(trakt_queue.kind='dismiss'))
 ORDER BY CASE WHEN kind IN ('start','pause','stop') THEN 0 ELSE 1 END,id LIMIT 1"))?;
        let mut rows = q.query([owner])?;
        rows.next()?
            .map(|r| {
                Ok(Operation {
                    target: target(r)?,
                    id: r.get(3)?,
                    kind: r.get(4)?,
                    at: r.get(5)?,
                    percent: r.get(6)?,
                    attempt: r.get(7)?,
                })
            })
            .transpose()
    }
    pub fn trakt_ack(&mut self, owner: &str, op: &Operation, remote: Option<i64>) -> Result<()> {
        let tx = self.connection.transaction()?;
        if op.kind == "rate" {
            tx.execute("UPDATE trakt_ratings SET synced=1 WHERE owner=? AND media_id=? AND at=? AND score=?",params![owner,op.target.media_id.as_str(),op.at,op.percent])?;
        }
        if op.kind == "add" {
            tx.execute(
                "UPDATE watchlist SET synced=1 WHERE owner=? AND media_id=?",
                params![owner, op.target.media_id.as_str()],
            )?;
        }
        if let Some(id) = remote {
            let (s, e) = op.target.sql_episode();
            tx.execute("UPDATE plays SET remote=? WHERE owner=? AND media_id=? AND season=? AND episode=? AND at=?",params![id,owner,op.target.media_id.as_str(),s,e,op.at])?;
        }
        tx.execute(
            "DELETE FROM trakt_queue WHERE owner=? AND id=?",
            params![owner, op.id],
        )?;
        tx.commit()?;
        Ok(())
    }
    /// Reconcile an optimistic completion when Trakt explicitly reports a pause.
    pub fn trakt_paused(&mut self, owner: &str, op: &Operation) -> Result<()> {
        let tx = self.connection.transaction()?;
        let (s, e) = op.target.sql_episode();
        let m = op.target.media_id.as_str();
        tx.execute("DELETE FROM plays WHERE owner=? AND media_id=? AND season=? AND episode=? AND at=? AND remote IS NULL",params![owner,m,s,e,op.at])?;
        tx.execute("UPDATE playback_progress SET completed=0 WHERE media_id=? AND season=? AND episode=? AND updated_at<=? AND EXISTS(SELECT 1 FROM trakt_session WHERE owner=?)",params![m,s,e,op.at,owner])?;
        tx.execute(
            "DELETE FROM trakt_queue WHERE owner=? AND id=?",
            params![owner, op.id],
        )?;
        rebuild_history(&tx)?;
        tx.commit()?;
        Ok(())
    }
    /// Only remove hides previously reported by this account. A queued
    /// local decision wins over an older remote snapshot.
    pub fn trakt_dropped(
        &mut self,
        owner: &str,
        previous: &HashSet<String>,
        current: &HashSet<String>,
    ) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !tx
            .prepare("SELECT 1 FROM trakt_session WHERE owner=? AND connected")?
            .exists([owner])?
        {
            return Ok(());
        }
        for id in current.iter().chain(previous.difference(current)) {
            if !id.starts_with("trakt:show:") || tx.prepare_cached("SELECT 1 FROM trakt_queue WHERE owner=? AND media_id=? AND kind IN ('drop','undrop')")?.exists(params![owner,id])? {
                continue;
            }
            if current.contains(id) {
                tx.prepare_cached("INSERT OR IGNORE INTO library(media_id,favorite) VALUES(?,0)")?
                    .execute([id])?;
                tx.prepare_cached("INSERT OR IGNORE INTO resume_hidden VALUES(?)")?
                    .execute([id])?;
            } else {
                tx.prepare_cached("DELETE FROM resume_hidden WHERE media_id=?")?
                    .execute([id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn trakt_cache(&self, owner: &str, feed: &str, at: i64) -> Result<()> {
        self.connection.execute(
            "UPDATE trakt_accounts SET feed=?,fetched=? WHERE owner=?",
            params![feed, at, owner],
        )?;
        Ok(())
    }
    pub fn trakt_apply(
        &mut self,
        owner: &str,
        changes: Changes,
        activities: &str,
        at: i64,
    ) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !tx.query_row(
            "SELECT owner=? AND connected FROM trakt_session",
            [owner],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(Error::InvalidInput("Trakt account"));
        }
        if let Some(ratings) = changes.ratings {
            tx.execute("DELETE FROM trakt_ratings WHERE owner=? AND synced AND NOT EXISTS(SELECT 1 FROM trakt_queue q WHERE q.owner=trakt_ratings.owner AND q.media_id=trakt_ratings.media_id AND kind='rate')",[owner])?;
            let mut insert=tx.prepare("INSERT OR REPLACE INTO trakt_ratings SELECT ?1,?2,?3,?4,1 WHERE NOT EXISTS(SELECT 1 FROM trakt_queue WHERE owner=?1 AND media_id=?2 AND kind='rate')")?;
            for (id, score, at) in ratings {
                insert.execute(params![owner, id, score, at])?;
            }
        }
        let history_changed = changes.history.is_some();
        let progress_changed = changes.playback.is_some();
        if history_changed && !changes.append {
            tx.execute(
                "DELETE FROM plays WHERE owner=? AND remote IS NOT NULL",
                [owner],
            )?;
        }
        if changes.append {
            tx.execute("DELETE FROM plays WHERE owner=? AND remote=-1", [owner])?;
        }
        if changes.list.is_some() {
            tx.execute("DELETE FROM watchlist WHERE owner=? AND synced AND NOT EXISTS(SELECT 1 FROM trakt_queue q WHERE q.owner=watchlist.owner AND q.media_id=watchlist.media_id AND kind IN ('add','remove'))",[owner])?;
        }
        if changes.playback.is_some() {
            tx.execute(
                "DELETE FROM playback_progress WHERE source_id='trakt:progress'
                AND NOT EXISTS(SELECT 1 FROM resume_hidden h WHERE h.media_id=playback_progress.media_id)
                AND NOT EXISTS(SELECT 1 FROM trakt_queue q JOIN trakt_session USING(owner) WHERE q.media_id=playback_progress.media_id AND kind='pause')",
                [],
            )?;
        }
        for (kind, items) in [
            ("history", changes.history),
            ("list", changes.list),
            ("playback", changes.playback),
        ] {
            for item in items.into_iter().flatten() {
                let m = item.media.id.as_str();
                let (s, e) = item
                    .episode
                    .map_or((-1, -1), |k| (i64::from(k.season), i64::from(k.episode)));
                if !tx
                    .prepare_cached("SELECT 1 FROM media_records WHERE media_id=?")?
                    .exists([m])?
                {
                    Self::write_media(&tx, &item.media)?;
                }
                tx.prepare_cached("INSERT OR IGNORE INTO library(media_id,favorite) VALUES(?,0)")?
                    .execute([m])?;
                match kind {
                    "history" => {
                        tx.prepare_cached("INSERT INTO plays SELECT ?1,?2,?3,?4,?5,?6 WHERE NOT EXISTS(SELECT 1 FROM trakt_queue WHERE owner=?1 AND media_id=?2 AND season=?3 AND episode=?4 AND (kind='unwatch' OR (kind='delete_play' AND at=?5))) ON CONFLICT(owner,media_id,season,episode,at) DO UPDATE SET remote=excluded.remote")?.execute(params![owner,m,s,e,item.at,item.remote])?;
                    }
                    "list" => {
                        tx.prepare_cached("INSERT INTO watchlist SELECT ?1,?2,1 WHERE NOT EXISTS(SELECT 1 FROM trakt_queue WHERE owner=?1 AND media_id=?2 AND kind='remove') ON CONFLICT(owner,media_id) DO UPDATE SET synced=1")?.execute([owner,m])?;
                    }
                    _ => {
                        if let Some((pos, dur)) = item.progress {
                            // A new remote movie session can resume a dropped title.
                            // Ignore stale snapshots until the queued clear is resolved.
                            if m.starts_with("trakt:movie:") {
                                tx.prepare_cached("DELETE FROM resume_hidden WHERE media_id=?1
                                    AND EXISTS(SELECT 1 FROM playback_progress WHERE media_id=?1 AND updated_at<?2)
                                    AND NOT EXISTS(SELECT 1 FROM trakt_queue WHERE owner=?3 AND media_id=?1 AND kind='clear_playback' AND at>=?2)")?
                                    .execute(params![m,item.at,owner])?;
                            }
                            tx.prepare_cached("INSERT INTO playback_progress(media_id,season,episode,source_id,position_seconds,duration_seconds,updated_at,completed,origin)
 SELECT ?1,?2,?3,'trakt:progress',?4,?5,?6,0,'kadr' WHERE NOT EXISTS(SELECT 1 FROM plays WHERE owner=?7 AND media_id=?1 AND season=?2 AND episode=?3 AND at>=?6)
 ON CONFLICT(media_id,season,episode) DO UPDATE SET position_seconds=?4,duration_seconds=?5,updated_at=?6,completed=0,source_id='trakt:progress',file_id=NULL WHERE updated_at<?6")?.execute(params![m,s,e,pos,dur,item.at,owner])?;
                        }
                    }
                }
            }
        }
        if history_changed || progress_changed {
            reconcile_completed(&tx)?;
        }
        if history_changed {
            // A remotely removed play must not leave the resume projection completed.
            tx.execute("DELETE FROM playback_progress WHERE completed AND ((media_id LIKE 'trakt:movie:%' AND season=-1) OR (media_id LIKE 'trakt:show:%' AND season>=0))
              AND NOT EXISTS(SELECT 1 FROM plays p WHERE p.owner=? AND p.media_id=playback_progress.media_id AND p.season=playback_progress.season AND p.episode=playback_progress.episode)",[owner])?;
            rebuild_history(&tx)?;
        }
        tx.execute(
            &format!("UPDATE trakt_accounts SET activities=?,synced=CASE WHEN NOT EXISTS(
                SELECT 1 FROM trakt_queue CROSS JOIN trakt_options WHERE owner=?3 AND ({ENABLED_OPERATION})
            ) THEN ?2 ELSE synced END WHERE owner=?3"),
            params![activities, at, owner],
        )?;
        tx.commit()?;
        Ok(())
    }
}

impl Storage {
    pub fn trakt_attempt(&self, owner: &str, id: i64, at: i64) -> Result<bool> {
        Ok(self.connection.execute("UPDATE trakt_queue SET attempt=? WHERE owner=? AND id=? AND EXISTS(SELECT 1 FROM trakt_session WHERE connected AND owner=?2)",params![at,owner,id])?==1)
    }
    pub fn trakt_defer(&self, owner: &str, id: i64) -> Result<()> {
        self.connection.execute(
            "UPDATE trakt_queue SET retry=unixepoch()+3600 WHERE owner=? AND id=?",
            params![owner, id],
        )?;
        Ok(())
    }
    /// One row per play. Keep an independent open only if it represents a later session.
    pub fn history_page(&self, page: u32) -> Result<Vec<(crate::LibraryItem, bool)>> {
        let tx = self.connection.unchecked_transaction()?;
        let mut query=tx.prepare("
            WITH active AS (SELECT media_id,season,episode,at FROM plays JOIN trakt_session USING(owner))
            SELECT media_id,season,episode,at,1 FROM active
            UNION ALL
            SELECT h.media_id,h.season,h.episode,h.opened_at,0 FROM target_history h
            WHERE h.source_id!='trakt:history' AND NOT EXISTS(
                SELECT 1 FROM active a WHERE a.media_id=h.media_id AND a.season=h.season AND a.episode=h.episode AND a.at>=h.opened_at)
            ORDER BY 4 DESC,1,2,3 LIMIT 101 OFFSET ?")?;
        let mut rows = query.query([i64::from(page) * 100])?;
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            let target = target(row)?;
            let mut item = self.load_library_target(&target)?;
            item.opened_at = Some(row.get(3)?);
            let play = row.get(4)?;
            if play {
                item.progress = None;
            }
            items.push((item, play));
        }
        Ok(items)
    }

    pub fn remove_history_entry(&mut self, target: &PlaybackTarget, at: i64) -> Result<()> {
        target.validate()?;
        let (s, e) = target.sql_episode();
        let m = target.media_id.as_str();
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let owner: String = tx.query_row("SELECT owner FROM trakt_session", [], |r| r.get(0))?;
        let key = params![owner, m, s, e, at];
        let play=tx.query_row("SELECT remote FROM plays WHERE owner=? AND media_id=? AND season=? AND episode=? AND at=?",key,|row|row.get::<_,Option<i64>>(0)).optional()?;
        if let Some(remote) = play {
            let attempted=tx.query_row("SELECT EXISTS(SELECT 1 FROM trakt_queue WHERE owner=? AND media_id=? AND season=? AND episode=? AND at=? AND kind IN ('watch','stop') AND attempt IS NOT NULL)",key,|r|r.get::<_,bool>(0))?;
            tx.execute("DELETE FROM trakt_queue WHERE owner=? AND media_id=? AND season=? AND episode=? AND at=? AND kind IN ('watch','stop')",key)?;
            tx.execute("DELETE FROM plays WHERE owner=? AND media_id=? AND season=? AND episode=? AND at=?",key)?;
            if (remote.is_some()||attempted) && tx.execute("INSERT INTO trakt_queue(owner,media_id,season,episode,at,kind,percent) SELECT ?1,?2,?3,?4,?5,'delete_play',0 FROM trakt_session WHERE connected",key)?==1 {
                tx.execute("INSERT INTO trakt_removals VALUES(?,?)",params![tx.last_insert_rowid(),remote])?;
            }
            tx.execute("DELETE FROM playback_progress WHERE media_id=? AND season=? AND episode=? AND completed AND updated_at<=?",params![m,s,e,at])?;
            tx.execute("DELETE FROM target_history WHERE media_id=? AND season=? AND episode=? AND opened_at<=?",params![m,s,e,at])?;
        } else {
            tx.execute("DELETE FROM target_history WHERE media_id=? AND season=? AND episode=? AND opened_at=?",params![m,s,e,at])?;
        }
        rebuild_history(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn removal_id(&self, id: i64) -> Result<Option<i64>> {
        Ok(self
            .connection
            .query_row(
                "SELECT remote FROM trakt_removals WHERE operation=? AND remote>0",
                [id],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn trakt_history_boundary(&self, owner: &str) -> Result<(usize, i64)> {
        Ok(self.connection.query_row(
            "SELECT count(*),ifnull(max(remote),0) FROM plays WHERE owner=? AND remote>0",
            [owner],
            |r| Ok((r.get::<_, u32>(0)? as usize, r.get(1)?)),
        )?)
    }
    pub fn trakt_remote(&self, owner: &str, op: &Operation) -> Result<Option<i64>> {
        let (s, e) = op.target.sql_episode();
        Ok(self.connection.query_row("SELECT remote FROM plays WHERE owner=? AND media_id=? AND season=? AND episode=? AND at=? AND remote IS NOT NULL",params![owner,op.target.media_id.as_str(),s,e,op.at],|r|r.get(0)).optional()?)
    }
    pub fn trakt_newer(&self, op: &Operation) -> Result<bool> {
        let (s, e) = op.target.sql_episode();
        Ok(self.connection.query_row("SELECT EXISTS(SELECT 1 FROM playback_progress WHERE media_id=?1 AND season=?2 AND episode=?3 AND updated_at>?4 AND source_id='trakt:progress'
 UNION ALL SELECT 1 FROM plays JOIN trakt_session USING(owner) WHERE media_id=?1 AND season=?2 AND episode=?3 AND at>?4)",params![op.target.media_id.as_str(),s,e,op.at],|r|r.get(0))?)
    }
    pub fn trakt_started(&self) -> Result<Vec<String>> {
        let mut q=self.connection.prepare("SELECT media_id FROM plays JOIN trakt_session USING(owner) WHERE season>0 GROUP BY media_id ORDER BY max(at) DESC LIMIT 25")?;
        Ok(q.query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
}
