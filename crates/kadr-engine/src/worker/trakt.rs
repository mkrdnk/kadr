use super::*;
use chrono::{DateTime, SecondsFormat, Utc};
use kadr_catalog::account::{self, Failure, Reply};
use kadr_storage::trakt::{Account, Changes, Entry, Operation};
use serde_json::{Value, json};
use tokio::time::Instant;
mod auth;
mod feed;
mod pkce;
pub(super) mod scrobble;
mod sync;
pub(super) use scrobble::Scrobble;

#[derive(Clone, Copy)]
pub enum Action {
    Login { merge: bool },
    Logout,
    CancelLogin,
    MergeHistory,
    Option(usize, bool),
    Sync,
}
pub enum Status {
    Idle,
    Syncing,
    Authorize {
        url: String,
        paste: Option<mpsc::Sender<String>>,
    },
    Expired,
    Denied,
    CallbackUnavailable,
    Unauthorized,
    Offline,
    Limited,
    Vault,
    StorageError,
    InvalidResponse,
    Changed,
    ProgressPending,
    Pending,
    Error,
    Unconfigured,
}
pub struct View {
    pub options: [bool; 6],
    pub status: Status,
    pub name: Option<String>,
    pub avatar: Option<Arc<Vec<u8>>>,
    pub synced: Option<String>,
    pub local_plays: u32,
    pub recommendations: Vec<Media>,
    pub next: Vec<(Media, u16, u16)>,
}
pub struct Marks {
    pub ratings: std::collections::HashMap<String, u8>,
    pub dismissed: std::collections::HashSet<String>,
    pub watched: std::collections::HashMap<String, std::collections::HashSet<Option<(u16, u16)>>>,
    pub list: Vec<Media>,
}

fn db_error(_: kadr_storage::Error) -> Failure {
    Failure::Storage
}
fn iso(at: i64) -> String {
    DateTime::<Utc>::from_timestamp(at, 0)
        .unwrap_or_default()
        .to_rfc3339_opts(SecondsFormat::Secs, true)
}
fn timestamp(v: &Value) -> Option<i64> {
    DateTime::parse_from_rfc3339(v.as_str()?)
        .ok()
        .map(|d| d.timestamp())
        .filter(|t| *t >= 0)
}

pub(super) enum Message {
    Action(Action, Language),
    Client(Arc<Client>),
}
struct Service {
    metadata: metadata::Cache,
    db: Storage,
    client: Arc<Client>,
    id: &'static str,
    profile: String,
    tokens: Option<auth::Tokens>,
    avatar: Option<Arc<Vec<u8>>>,
    events: UnboundedSender<Event>,
    notify: mpsc::UnboundedSender<()>,
    ready: Instant,
}

pub(super) fn spawn(
    paths: &AppPaths,
    client: Arc<Client>,
    events: UnboundedSender<Event>,
    shutdown: CancellationToken,
) -> (mpsc::UnboundedSender<Message>, mpsc::UnboundedReceiver<()>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let (notify, changes) = mpsc::unbounded_channel();
    let path = paths.database_path();
    let metadata = metadata::Cache::new(paths);
    let id = option_env!("KADR_TRAKT_CLIENT_ID").unwrap_or_default();
    let _ = std::thread::Builder::new()
        .name("trakt".into())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            let Ok(db) = Storage::open(&path) else { return };
            let profile = format!("{:x}", Sha256::digest(path.as_os_str().as_encoded_bytes()));
            let mut service = Service {
                metadata,
                db,
                client,
                id,
                profile,
                tokens: None,
                avatar: None,
                events,
                notify,
                ready: Instant::now(),
            };
            runtime.block_on(async {
                tokio::select! {_=shutdown.cancelled()=>(),_=service.run(rx)=>()}
            })
        });
    (tx, changes)
}

impl Service {
    fn changed(&self) {
        let _ = self.notify.send(());
    }
    fn status(&self, status: Status) {
        let Ok(a) = self.db.trakt_account() else {
            return;
        };
        let feed: feed::Feed = if a.connected {
            serde_json::from_str(&a.feed).unwrap_or_default()
        } else {
            Default::default()
        };
        let _ = self.events.unbounded_send(Event::Trakt(Box::new(View {
            status,
            options: a.options,
            name: a.connected.then_some(a.name),
            avatar: self.avatar.clone(),
            synced: (a.connected && a.synced > 0).then(|| iso(a.synced)),
            local_plays: if a.connected {
                self.db.trakt_local_plays().unwrap_or_default()
            } else {
                0
            },
            recommendations: if a.options[5] {
                feed.recommendations
            } else {
                vec![]
            },
            next: if a.options[0] { feed.next } else { vec![] },
        })));
    }
    async fn request(
        &mut self,
        path: &str,
        token: Option<&str>,
        body: Option<&Value>,
    ) -> Result<Reply, Failure> {
        tokio::time::sleep_until(self.ready).await;
        let result = self.client.account(path, token, body).await;
        let delay = match &result {
            Err(Failure::Retry(s)) => Duration::from_secs((*s).clamp(1, 86400)),
            _ => Duration::from_millis(if body.is_some() { 1050 } else { 320 }),
        };
        self.ready = Instant::now() + delay;
        result
    }
    async fn run(&mut self, mut rx: mpsc::UnboundedReceiver<Message>) {
        let mut next = Instant::now();

        let mut action = None;
        let mut language = Language::default();
        let mut failures = 0u32;
        loop {
            let configured = kadr_core::catalog::valid_trakt_client_id(self.id);
            if !configured && action.is_none() {
                self.status(Status::Unconfigured);
            }
            // Apply local settings before polling the cancellable network work.
            if let Some(Action::Option(index, value)) = action {
                if self.db.trakt_option(index, value).is_err() {
                    self.status(Status::StorageError);
                    action = None;
                    continue;
                }
                self.status(Status::Idle);
            }
            let job = async {
                if matches!(action, Some(Action::CancelLogin)) {
                    self.status(Status::Idle);
                    return Ok(());
                }
                if matches!(action, Some(Action::Logout)) {
                    return self.logout().await;
                }
                if !configured {
                    return Ok(());
                }
                if let Some(Action::Login { merge }) = action {
                    self.login(merge, language).await?;
                }
                let a = self.db.trakt_account().map_err(db_error)?;
                if !a.connected {
                    return Ok(());
                }
                if matches!(action, Some(Action::MergeHistory)) {
                    self.db.trakt_merge_history().map_err(db_error)?;
                }
                if self.tokens.as_ref().is_none_or(|t| t.owner != a.owner) {
                    self.tokens = Some(auth::Tokens::load(&a, &self.profile)?);
                }
                let full = action.is_some() || Instant::now() >= next;
                if !full && self.db.trakt_pending(&a.owner).map_err(db_error)?.is_none() {
                    return Ok(());
                }
                self.status(Status::Syncing);
                let refresh = full
                    && (a.feed.is_empty()
                        || now() - a.fetched >= 3600
                        || matches!(action, Some(Action::Sync | Action::Login { .. })));
                if refresh && a.options[5] {
                    self.recommendations(&a).await?;
                }
                if full && (a.options[0] || a.options[1] || a.options[3] || a.options[4]) {
                    self.pull(&a).await?;
                }
                if full {
                    next = Instant::now() + Duration::from_secs(300);
                }
                let mut wrote = false;
                for _ in 0..20 {
                    let Some(op) = self.db.trakt_pending(&a.owner).map_err(db_error)? else {
                        break;
                    };
                    let id = op.id;
                    if let Err(error) = self.push(&a.owner, op).await {
                        if matches!(
                            error,
                            Failure::Http(400 | 404 | 420 | 422 | 426) | Failure::Invalid
                        ) {
                            self.db.trakt_defer(&a.owner, id).map_err(db_error)?;
                            if !matches!(error, Failure::Http(420 | 426)) {
                                // A rejected item must not stop unrelated writes.
                                continue;
                            }
                        }
                        return Err(error);
                    }
                    wrote = true;
                }
                if wrote {
                    next = Instant::now() + Duration::from_secs(10);
                }
                if full {
                    if self.avatar.is_none() && !a.avatar.is_empty() {
                        self.avatar = self.client.avatar(&a.avatar).await.map(Arc::new);
                    }
                    let mut current = self.db.trakt_account().map_err(db_error)?;
                    let changed = a.activities != current.activities;
                    if a.options[0] {
                        self.refresh_dropped(
                            &mut current,
                            matches!(action, Some(Action::Sync | Action::Login { .. })) || changed,
                        )
                        .await?;
                    }
                    if refresh || changed {
                        if a.options[5] && !refresh {
                            self.recommendations(&current).await?;
                        }
                        if a.options[0] {
                            self.next_episodes(&a.owner).await?;
                        }
                    }
                }
                self.status(
                    match self
                        .db
                        .trakt_deferred(&a.owner)
                        .map_err(db_error)?
                        .as_deref()
                    {
                        Some("pause" | "start") => Status::ProgressPending,
                        Some(_) => Status::Pending,
                        None => Status::Idle,
                    },
                );
                Ok::<_, Failure>(())
            };
            let message = tokio::select! {
                biased;
                // Poll once before taking another message so a queued logout
                // always commits the local disconnect before network cancellation.
                result=job=>{
                    let retry;
                    if let Err(error)=result{
                        failures=(failures+1).min(7);
                        let delay=match &error{
                            Failure::Retry(s)=>(*s).clamp(1,86400),
                            Failure::Http(401|403|410)=>900,
                            _=>5u64<<failures,
                        };
                        retry=Instant::now()+Duration::from_secs(delay);
                        next=retry;
                        self.status(match error{
                            Failure::Http(410)=>Status::Expired,
                            Failure::Http(401|403)=>Status::Unauthorized,
                            Failure::Denied=>Status::Denied,
                            Failure::CallbackUnavailable=>Status::CallbackUnavailable,
                            Failure::Offline=>Status::Offline,
                            Failure::Retry(_)|Failure::Http(420|426)=>Status::Limited,
                            Failure::Vault=>Status::Vault,
                            Failure::Storage=>Status::StorageError,
                            Failure::Invalid=>Status::InvalidResponse,
                            Failure::PageChanged=>Status::Changed,
                            _=>Status::Error,
                        });
                    } else {failures=0;retry=Instant::now();}
                    tokio::select!{
                        message=rx.recv()=>message,
                        _=tokio::time::sleep_until(retry.max(Instant::now()+Duration::from_secs(2))),if configured && self.db.trakt_connected()=>{action=None;continue}
                    }
                },
                message=rx.recv()=>message,
            };
            action = Some(match message {
                Some(Message::Action(a, current_language)) => {
                    language = current_language;
                    a
                }
                Some(Message::Client(c)) => {
                    self.client = c;
                    Action::Sync
                }
                None => break,
            });
        }
    }
}

fn stored_media(db: &Storage, id: &str) -> Option<Media> {
    let r = db.media_record(&MediaId::new(id).ok()?).ok()??;
    Some(Media {
        id: id.to_owned(),
        title: r.title,
        original_title: r.original_title,
        year: r.year,
        description: r.description,
        poster_url: crate::dto::public_catalog_poster(r.poster_url),
        attribution: r.attribution,
        kind: account::identity(id)?.0,
        external: Default::default(),
        aired_episodes: None,
        rating_tenths: None,
        runtime_minutes: None,
        genres: vec![],
        certification: None,
        external_ratings: vec![],
        backdrop_url: None,
        episodes: vec![],
        license: None,
        source_page: String::new(),
    })
}

impl Worker {
    pub(super) fn publish_marks(&self) {
        if let Ok(marks) = self.storage.trakt_marks() {
            let mut list = marks
                .listed
                .iter()
                .filter_map(|id| stored_media(&self.storage, id.as_str()))
                .collect::<Vec<_>>();
            list.sort_by(|a, b| a.title.cmp(&b.title));
            let mut watched = std::collections::HashMap::<_, std::collections::HashSet<_>>::new();
            for target in marks.watched {
                watched
                    .entry(target.media_id.as_str().to_owned())
                    .or_default()
                    .insert(target.episode.map(|e| (e.season, e.episode)));
            }
            self.send(Event::Marks(Marks {
                watched,
                list,
                ratings: marks.ratings,
                dismissed: marks.dismissed,
            }));
        }
    }
    pub(super) fn mark_aired(&mut self, details: &MediaDetails) {
        let media = &details.media;
        let Some(airings) = &details.episode_airings else {
            return;
        };
        if let Some(record) = media_record(media) {
            self.save_catalog_snapshot(&record, &media.episodes);
        }
        let Ok(marks) = self.storage.trakt_marks() else {
            return;
        };
        let Ok(media_id) = MediaId::new(&media.id) else {
            return;
        };
        let keys = airings
            .iter()
            .filter(|a| a.season > 0 && a.number > 0 && a.first_aired_at <= now())
            .filter(|a| {
                !marks.watched.contains(&PlaybackTarget {
                    media_id: media_id.clone(),
                    episode: EpisodeKey::new(a.season, a.number).ok(),
                })
            })
            .map(|a| (a.season, a.number))
            .collect();
        self.mark(media.id.clone(), Some(keys), true);
    }

    pub(super) fn card_mark(
        &mut self,
        id: String,
        title: String,
        poster: Option<String>,
        watchlist: bool,
        value: bool,
    ) {
        let Some((kind, _)) = account::identity(&id) else {
            return;
        };
        let Ok(media_id) = MediaId::new(&id) else {
            return;
        };
        if self
            .storage
            .media_record(&media_id)
            .is_ok_and(|r| r.is_none())
        {
            let record = MediaRecord {
                id: media_id.clone(),
                title,
                poster_url: crate::dto::public_catalog_poster(poster),
                original_title: None,
                year: None,
                description: String::new(),
                kind: if kind == MediaKind::Movie {
                    kadr_storage::MediaKind::Movie
                } else {
                    kadr_storage::MediaKind::Series
                },
                attribution: "Trakt".into(),
            };
            if self.storage.upsert_media(&record).is_err() {
                return;
            }
        }
        if watchlist || kind == MediaKind::Movie {
            self.mark(id, (!watchlist).then(Vec::new), value);
        } else if !value {
            if let Ok(marks) = self.storage.trakt_marks() {
                let keys = marks
                    .watched
                    .into_iter()
                    .filter(|t| t.media_id == media_id)
                    .filter_map(|t| t.episode.map(|ep| (ep.season, ep.episode)))
                    .collect();
                self.mark(id, Some(keys), false);
            }
        } else if let Some(details) = self
            .cached_details(&id)
            .filter(|d| d.episode_airings.is_some())
        {
            self.mark_aired(&details);
        } else if let Ok(a) = self.storage.trakt_account() {
            let cancel = self.shutdown.child_token();
            let client = self.catalog.clone();
            let revision = self.catalog_revision;
            let output = self.catalog_results.clone();
            let cache = self.metadata.clone();
            let language = self.settings.language;
            self.catalog_jobs.spawn(async move {
                let result = client
                    .refresh_details_with_airings(&id, vec![], &cancel)
                    .await
                    .map_err(|e| settings::catalog_error(language, e));
                if let Ok(details) = &result {
                    cache.store_details(details).await;
                }
                let _ = output.send(CatalogResult {
                    revision,
                    cancel,
                    answer: CatalogAnswer::MarkSeries(a.owner, result.map(Box::new)),
                });
            });
        }
    }

    pub(super) fn feedback(&mut self, id: String, score: Option<u8>) {
        if account::identity(&id).is_none() {
            return;
        }
        let Ok(media_id) = MediaId::new(id) else {
            return;
        };
        let action = if score.is_some() { "rate" } else { "dismiss" };
        if self
            .storage
            .trakt_change(
                &[PlaybackTarget {
                    media_id,
                    episode: None,
                }],
                action,
                now(),
                f64::from(score.unwrap_or_default()),
            )
            .is_ok()
        {
            self.publish_marks();
        }
    }
    pub(super) fn mark(&mut self, id: String, episodes: Option<Vec<(u16, u16)>>, value: bool) {
        let Some((kind, _)) = account::identity(&id) else {
            return;
        };
        let Ok(media_id) = MediaId::new(&id) else {
            return;
        };
        let mut targets = Vec::new();
        let action = if let Some(episodes) = episodes {
            if kind == MediaKind::Movie && episodes.is_empty() {
                targets.push(PlaybackTarget {
                    media_id,
                    episode: None,
                });
            } else if kind == MediaKind::Series {
                for (s, e) in episodes {
                    if let Ok(key) = EpisodeKey::new(s, e) {
                        targets.push(PlaybackTarget {
                            media_id: media_id.clone(),
                            episode: Some(key),
                        })
                    }
                }
            }
            if value { "watch" } else { "unwatch" }
        } else {
            targets.push(PlaybackTarget {
                media_id,
                episode: None,
            });
            if value { "add" } else { "remove" }
        };
        if self
            .storage
            .trakt_change(&targets, action, now(), 100.)
            .is_ok()
        {
            self.publish_marks();
            self.publish_library();
        } else {
            self.status(
                Level::Error,
                self.settings.language.text(
                    "Не удалось сохранить отметку.",
                    "Could not save this change.",
                ),
            );
        }
    }
}
