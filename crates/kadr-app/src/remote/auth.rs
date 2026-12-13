use std::{
    collections::HashMap,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use qrcode::{Color, QrCode};
use rand::{RngCore, rngs::OsRng};
use subtle::ConstantTimeEq;
use tokio::{sync::watch, time::Instant};
use tokio_util::sync::CancellationToken;

use super::protocol::PairRequest;

const PAIR_LIFETIME: Duration = Duration::from_secs(5 * 60);
pub(crate) const SESSION_LIFETIME: Duration = Duration::from_secs(12 * 60 * 60);
const MAX_DEVICES: usize = 16;

pub type DeviceId = u64;

#[derive(Clone, PartialEq, Eq)]
pub struct PairedDevice {
    pub id: DeviceId,
    pub name: String,
    pub connected: bool,
}

#[derive(Clone)]
pub struct PairingInfo {
    pub url: String,
    pub pin: String,
    pub qr: QrMatrix,
}

/// Row-major QR modules, with dark modules set to true. Render with a four-module quiet zone.
#[derive(Clone)]
pub struct QrMatrix {
    pub size: usize,
    pub modules: Vec<bool>,
}

struct Grant {
    token: String,
    expires: Instant,
    info: PairingInfo,
}

pub(crate) struct Auth {
    grant: Option<Grant>,
    sessions: HashMap<String, Arc<Device>>,
    next_id: DeviceId,
}

pub(crate) enum PairError {
    Invalid,
    Capacity,
    Unavailable,
}

impl Auth {
    pub(crate) fn new() -> Self {
        Self {
            grant: None,
            sessions: HashMap::new(),
            next_id: 1,
        }
    }

    pub(crate) fn renew(&mut self, base_url: &str, now: Instant) -> io::Result<PairingInfo> {
        let token = random_secret()?;
        let pin = random_pin()?;
        let url = format!("{base_url}/#pair={token}");
        let qr = QrCode::new(url.as_bytes())
            .map_err(|_| io::Error::other("remote pairing QR could not be generated"))?;
        let info = PairingInfo {
            url,
            pin,
            qr: QrMatrix {
                size: qr.width(),
                modules: qr
                    .into_colors()
                    .into_iter()
                    .map(|c| c == Color::Dark)
                    .collect(),
            },
        };
        self.grant = Some(Grant {
            token,
            expires: now + PAIR_LIFETIME,
            info: info.clone(),
        });
        Ok(info)
    }

    pub(crate) fn pairing(&self, now: Instant) -> Option<PairingInfo> {
        self.grant
            .as_ref()
            .filter(|grant| grant.expires > now)
            .map(|grant| grant.info.clone())
    }

    pub(crate) fn pair(&mut self, request: PairRequest, now: Instant) -> Result<String, PairError> {
        let grant = self
            .grant
            .as_ref()
            .filter(|grant| grant.expires > now)
            .ok_or(PairError::Invalid)?;
        let (matches, name): (bool, _) = match request {
            PairRequest::Token(request) => (
                grant
                    .token
                    .as_bytes()
                    .ct_eq(request.token.as_bytes())
                    .into(),
                request.name,
            ),
            PairRequest::Pin(request) => (
                grant
                    .info
                    .pin
                    .as_bytes()
                    .ct_eq(request.pin.as_bytes())
                    .into(),
                request.name,
            ),
        };
        if !matches {
            return Err(PairError::Invalid);
        }
        let active = self
            .sessions
            .values()
            .filter(|device| device.expires > now)
            .count();
        if active >= MAX_DEVICES {
            return Err(PairError::Capacity);
        }
        let secret = random_secret().map_err(|_| PairError::Unavailable)?;
        if self.sessions.contains_key(&secret) {
            return Err(PairError::Unavailable);
        }
        let id = self.next_id;
        self.next_id = id.checked_add(1).ok_or(PairError::Unavailable)?;
        self.reap(now);
        self.sessions.insert(
            secret.clone(),
            Arc::new(Device {
                id,
                name,
                connected: AtomicBool::new(false),
                expires: now + SESSION_LIFETIME,
                revoked: CancellationToken::new(),
                active: Mutex::new(None),
            }),
        );
        self.grant = None;
        Ok(secret)
    }

    pub(crate) fn reap(&mut self, now: Instant) -> bool {
        let expired_grant = self
            .grant
            .as_ref()
            .is_some_and(|grant| grant.expires <= now);
        if expired_grant {
            self.grant = None;
        }
        let previous_count = self.sessions.len();
        self.sessions.retain(|_, device| device.expires > now);
        expired_grant || self.sessions.len() != previous_count
    }

    pub(crate) fn authenticate(&self, secret: &str, now: Instant) -> Option<Arc<Device>> {
        self.sessions
            .get(secret)
            .filter(|device| device.expires > now)
            .cloned()
    }

    pub(crate) fn devices(&self, now: Instant) -> Vec<PairedDevice> {
        let mut devices: Vec<_> = self
            .sessions
            .values()
            .filter(|device| device.expires > now)
            .map(|device| PairedDevice {
                id: device.id,
                name: device.name.clone(),
                connected: device.connected.load(Ordering::Acquire),
            })
            .collect();
        devices.sort_by_key(|device| device.id);
        devices
    }

    pub(crate) fn remove(&mut self, id: DeviceId) -> Option<Arc<Device>> {
        let mut removed = None;
        self.sessions.retain(|_, device| {
            if device.id == id {
                removed = Some(Arc::clone(device));
                false
            } else {
                true
            }
        });
        removed
    }

    pub(crate) fn take_devices(&mut self) -> Vec<Arc<Device>> {
        self.sessions.drain().map(|(_, device)| device).collect()
    }
}

pub(crate) struct Device {
    id: DeviceId,
    name: String,
    connected: AtomicBool,
    pub(crate) expires: Instant,
    revoked: CancellationToken,
    active: Mutex<Option<Arc<Connection>>>,
}

impl Device {
    pub(crate) fn connect(self: Arc<Self>, details: watch::Sender<()>) -> Option<Client> {
        let (connection, first_connection) = {
            let mut active = self
                .active
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if self.revoked.is_cancelled() || self.expires <= Instant::now() {
                return None;
            }
            let connection = Arc::new(Connection {
                lifetime: self.revoked.child_token(),
                displaced: AtomicBool::new(false),
            });
            if let Some(previous) = active.replace(Arc::clone(&connection)) {
                previous.displaced.store(true, Ordering::Release);
                previous.lifetime.cancel();
            }
            let was_connected = self.connected.swap(true, Ordering::AcqRel);
            (connection, !was_connected)
        };
        if first_connection {
            details.send_replace(());
        }
        Some(Client {
            device: self,
            connection,
            details,
        })
    }

    pub(crate) fn revoke(&self) {
        let _active = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.revoked.cancel();
    }

    pub(crate) fn dispatch<R>(
        &self,
        lifetime: &CancellationToken,
        service: &CancellationToken,
        apply: impl FnOnce() -> R,
    ) -> Option<R> {
        // Revoke, disconnect, replacement and dispatch are serialized for each device.
        let _active = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if service.is_cancelled() || lifetime.is_cancelled() || self.expires <= Instant::now() {
            return None;
        }
        Some(apply())
    }
}

pub(crate) struct Client {
    pub(crate) device: Arc<Device>,
    connection: Arc<Connection>,
    details: watch::Sender<()>,
}

struct Connection {
    lifetime: CancellationToken,
    displaced: AtomicBool,
}

impl Client {
    pub(crate) fn lifetime(&self) -> &CancellationToken {
        &self.connection.lifetime
    }

    pub(crate) fn was_displaced(&self) -> bool {
        self.connection.displaced.load(Ordering::Acquire)
            && !self.device.revoked.is_cancelled()
            && self.device.expires > Instant::now()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let disconnected = {
            let mut active = self
                .device
                .active
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            self.connection.lifetime.cancel();
            if active
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &self.connection))
            {
                *active = None;
                self.device.connected.store(false, Ordering::Release);
                true
            } else {
                false
            }
        };
        if disconnected {
            self.details.send_replace(());
        }
    }
}

fn random_bytes<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| io::Error::other("remote credentials could not be generated"))?;
    Ok(bytes)
}

fn random_secret() -> io::Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(random_bytes::<32>()?))
}

fn random_pin() -> io::Result<String> {
    loop {
        let [first, second, third] = random_bytes::<3>()?;
        let value = u32::from_be_bytes([0, first, second, third]);
        // Use complete blocks of one million values for an unbiased six-digit PIN.
        if value < 16_000_000 {
            return Ok(format!("{:06}", value % 1_000_000));
        }
    }
}
