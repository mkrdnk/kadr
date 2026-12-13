use std::{collections::HashMap, time::Duration};

use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use zbus::{
    Connection,
    connection::Builder,
    zvariant::{OwnedFd, OwnedObjectPath, Value},
};

use super::REASON;

const APP_ID: &str = "dev.kadr.Kadr";
const SUSPEND_AND_IDLE: u32 = 4 | 8;
const BUS_TIMEOUT: Duration = Duration::from_secs(2);
const PORTAL: &str = "org.freedesktop.portal.Desktop";
const GNOME: &str = "org.gnome.SessionManager";
const GNOME_PATH: &str = "/org/gnome/SessionManager";
const SCREENSAVER: &str = "org.freedesktop.ScreenSaver";
const SCREENSAVER_PATH: &str = "/org/freedesktop/ScreenSaver";

enum Request {
    Portal(OwnedObjectPath),
    Gnome(u32),
    Screensaver(u32),
}

impl Request {
    async fn release(self, bus: &Connection) {
        let _ = match self {
            Self::Portal(path) => {
                bus.call_method(
                    Some(PORTAL),
                    path,
                    Some("org.freedesktop.portal.Request"),
                    "Close",
                    &(),
                )
                .await
            }
            Self::Gnome(cookie) => {
                bus.call_method(
                    Some(GNOME),
                    GNOME_PATH,
                    Some(GNOME),
                    "Uninhibit",
                    &(cookie,),
                )
                .await
            }
            Self::Screensaver(cookie) => {
                bus.call_method(
                    Some(SCREENSAVER),
                    SCREENSAVER_PATH,
                    Some(SCREENSAVER),
                    "UnInhibit",
                    &(cookie,),
                )
                .await
            }
        };
    }
}

pub(super) async fn inhibit(stop: CancellationToken) {
    // Each playback interval uses its own connection. Dropping it also releases
    // any inhibitor whose reply has not arrived yet.
    let (session, idle) = tokio::select! {
        biased;
        () = stop.cancelled() => return,
        locks = acquire() => locks,
    };

    stop.cancelled().await;
    drop(idle);
    if let Some((bus, request)) = session {
        request.release(&bus).await;
    }
}

async fn acquire() -> (Option<(Connection, Request)>, Option<OwnedFd>) {
    let Some(bus) = connect(Builder::session()).await else {
        return (None, logind_idle().await);
    };
    if let Some(request) = portal(&bus).await {
        return (Some((bus, request)), None);
    }
    if let Some(request) = gnome_session(&bus).await {
        return (Some((bus, request)), None);
    }
    let (screen, idle) = tokio::join!(screensaver(&bus), logind_idle());
    (screen.map(|request| (bus, request)), idle)
}

async fn connect(builder: zbus::Result<Builder<'_>>) -> Option<Connection> {
    timeout(
        BUS_TIMEOUT,
        builder.ok()?.method_timeout(BUS_TIMEOUT).build(),
    )
    .await
    .ok()?
    .ok()
}

async fn portal(bus: &Connection) -> Option<Request> {
    let options = HashMap::from([("reason", Value::from(REASON))]);
    let reply = bus
        .call_method(
            Some(PORTAL),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Inhibit"),
            "Inhibit",
            &("", SUSPEND_AND_IDLE, options),
        )
        .await
        .ok()?;
    reply.body().deserialize().ok().map(Request::Portal)
}

async fn gnome_session(bus: &Connection) -> Option<Request> {
    let reply = bus
        .call_method(
            Some(GNOME),
            GNOME_PATH,
            Some(GNOME),
            "Inhibit",
            &(APP_ID, 0_u32, REASON, SUSPEND_AND_IDLE),
        )
        .await
        .ok()?;
    reply.body().deserialize().ok().map(Request::Gnome)
}

async fn screensaver(bus: &Connection) -> Option<Request> {
    let reply = bus
        .call_method(
            Some(SCREENSAVER),
            SCREENSAVER_PATH,
            Some(SCREENSAVER),
            "Inhibit",
            &(APP_ID, REASON),
        )
        .await
        .ok()?;
    reply.body().deserialize().ok().map(Request::Screensaver)
}

async fn logind_idle() -> Option<OwnedFd> {
    let bus = connect(Builder::system()).await?;
    let reply = bus
        .call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            Some("org.freedesktop.login1.Manager"),
            "Inhibit",
            &("idle", "Kadr", REASON, "block"),
        )
        .await
        .ok()?;
    reply.body().deserialize().ok()
}
