//! LAN remote transport. The desktop owns the runtime and enables the listener explicitly.

mod auth;
mod limits;
mod network;
mod protocol;
mod server;

pub use auth::{DeviceId, PairedDevice, PairingInfo, QrMatrix};
pub use network::{NetworkInterface, interfaces, recommended_interface};
pub use protocol::{Action, Command, Direction, Playback, Snapshot, TextInput, Track};
pub use server::{QueuedCommand, RemoteServer, RemoteStatus, WebAssets};

#[cfg(test)]
mod tests;
