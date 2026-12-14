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
 INSERT OR IGNORE INTO plays SELECT '',media_id,season,episode,updated_at,NULL FROM playback_progress WHERE completed AND ((media_id LIKE 'trakt:movie:%' AND season=-1) OR (media_id LIKE 'trakt:show:%' AND season>=0));
 ")?;
    for table in ARCHIVE {
        c.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS archived_{table} AS SELECT '' owner,* FROM {table} WHERE 0;"
        ))?;
    }
    Ok(())
}

const ARCHIVE: [&str; 4] = [
    "target_history",
    "playback_progress",
    "resume_hidden",
    "resume_eof",
];

#[derive(Default, Debug)]
pub struct Account {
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

impl Storage {
    pub fn trakt_account(&self) -> Result<Account> {
        Ok(self.connection.query_row("SELECT owner,connected,ifnull(name,''),ifnull(avatar,''),ifnull(activities,''),ifnull(synced,0),ifnull(feed,''),ifnull(fetched,0) FROM trakt_session LEFT JOIN trakt_accounts USING(owner)",[],|r|Ok(Account{owner:r.get(0)?,connected:r.get(1)?,name:r.get(2)?,avatar:r.get(3)?,activities:r.get(4)?,synced:r.get(5)?,feed:r.get(6)?,fetched:r.get(7)?}))?)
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
        if old.is_empty() {
            for table in ["plays", "watchlist"] {
                tx.execute(
                    &format!("UPDATE {table} SET owner=? WHERE owner=''"),
                    [owner],
                )?;
            }
            if merge {
                tx.execute("INSERT INTO trakt_queue(owner,media_id,season,episode,kind,at,percent) SELECT owner,media_id,season,episode,'watch',at,100 FROM plays WHERE owner=?",[owner])?;
                tx.execute("INSERT INTO trakt_queue(owner,media_id,season,episode,kind,at,percent) SELECT ?,media_id,season,episode,'pause',updated_at,position_seconds*100/duration_seconds FROM playback_progress WHERE ((media_id LIKE 'trakt:movie:%' AND season=-1) OR (media_id LIKE 'trakt:show:%' AND season>=0)) AND NOT completed AND duration_seconds>0 AND position_seconds>0",[owner])?;
                tx.execute("INSERT INTO trakt_queue(owner,media_id,season,episode,kind,at,percent) SELECT owner,media_id,-1,-1,'add',unixepoch(),0 FROM watchlist WHERE owner=?",[owner])?;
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
        for t in targets {
            t.validate()?;
            let (s, e) = t.sql_episode();
            let m = t.media_id.as_str();
            if !m.starts_with("trakt:") {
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
                "start" | "pause" | "stop" => {}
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
            tx.execute("INSERT INTO trakt_queue(owner,media_id,season,episode,kind,at,percent) SELECT owner,?,?,?,?,?,? FROM trakt_session WHERE connected",params![m,s,e,kind,at,percent])?;
        }
        if kind == "unwatch" {
            rebuild_history(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn trakt_pending(&self, owner: &str) -> Result<Option<Operation>> {
        let mut q=self.connection.prepare("SELECT media_id,season,episode,id,kind,at,percent,attempt FROM trakt_queue JOIN trakt_session USING(owner)
 WHERE owner=? AND connected AND retry<=unixepoch()
 AND NOT EXISTS(SELECT 1 FROM trakt_queue prior WHERE prior.owner=trakt_queue.owner AND prior.media_id=trakt_queue.media_id
 AND prior.season=trakt_queue.season AND prior.episode=trakt_queue.episode AND prior.id<trakt_queue.id
 AND (prior.kind IN ('add','remove'))=(trakt_queue.kind IN ('add','remove')))
 ORDER BY CASE WHEN kind IN ('start','pause','stop') THEN 0 ELSE 1 END,id LIMIT 1")?;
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
                "DELETE FROM playback_progress WHERE source_id='trakt:progress'",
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
                        tx.prepare_cached("INSERT INTO plays SELECT ?1,?2,?3,?4,?5,?6 WHERE NOT EXISTS(SELECT 1 FROM trakt_queue WHERE owner=?1 AND media_id=?2 AND season=?3 AND episode=?4 AND kind='unwatch') ON CONFLICT(owner,media_id,season,episode,at) DO UPDATE SET remote=excluded.remote")?.execute(params![owner,m,s,e,item.at,item.remote])?;
                    }
                    "list" => {
                        tx.prepare_cached("INSERT INTO watchlist SELECT ?1,?2,1 WHERE NOT EXISTS(SELECT 1 FROM trakt_queue WHERE owner=?1 AND media_id=?2 AND kind='remove') ON CONFLICT(owner,media_id) DO UPDATE SET synced=1")?.execute([owner,m])?;
                    }
                    _ => {
                        if let Some((pos, dur)) = item.progress {
                            tx.prepare_cached("INSERT INTO playback_progress(media_id,season,episode,source_id,position_seconds,duration_seconds,updated_at,completed,origin)
 SELECT ?1,?2,?3,'trakt:progress',?4,?5,?6,0,'kadr' WHERE NOT EXISTS(SELECT 1 FROM plays WHERE owner=?7 AND media_id=?1 AND season=?2 AND episode=?3 AND at>=?6)
 ON CONFLICT(media_id,season,episode) DO UPDATE SET position_seconds=?4,duration_seconds=?5,updated_at=?6,completed=0,source_id='trakt:progress',file_id=NULL WHERE updated_at<?6")?.execute(params![m,s,e,pos,dur,item.at,owner])?;
                        }
                    }
                }
            }
        }
        if history_changed || progress_changed {
            tx.execute("UPDATE playback_progress SET completed=1 WHERE media_id LIKE 'trakt:%' AND EXISTS(SELECT 1 FROM plays p WHERE owner=? AND p.media_id=playback_progress.media_id AND p.season=playback_progress.season AND p.episode=playback_progress.episode AND p.at>=updated_at)",[owner])?;
        }
        if history_changed {
            // A remotely removed play must not leave the resume projection completed.
            tx.execute("DELETE FROM playback_progress WHERE completed AND ((media_id LIKE 'trakt:movie:%' AND season=-1) OR (media_id LIKE 'trakt:show:%' AND season>=0))
              AND NOT EXISTS(SELECT 1 FROM plays p WHERE p.owner=? AND p.media_id=playback_progress.media_id AND p.season=playback_progress.season AND p.episode=playback_progress.episode)",[owner])?;
            rebuild_history(&tx)?;
        }
        tx.execute(
            "UPDATE trakt_accounts SET activities=?,synced=CASE WHEN NOT EXISTS(SELECT 1 FROM trakt_queue WHERE owner=?3) THEN ?2 ELSE synced END WHERE owner=?3",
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
