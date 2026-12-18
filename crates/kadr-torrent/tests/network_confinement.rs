//! A dedicated test process: unrelated tests cannot add/remove network sockets
//! during the descriptor inspection. Linux-only evidence, not no-egress tracing.
#![cfg(target_os = "linux")]

use std::{collections::HashSet, fs, io, mem, os::fd::RawFd, path::PathBuf, time::Duration};

use kadr_torrent::LocalSession;

fn socket_option(fd: RawFd, name: libc::c_int) -> Option<libc::c_int> {
    let mut value: libc::c_int = 0;
    let mut len = mem::size_of_val(&value) as libc::socklen_t;
    // SAFETY: getsockopt only borrows fd and writes within the supplied, sized
    // integer. Non-socket/vanished descriptors are rejected by the kernel.
    let result = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            name,
            (&mut value as *mut libc::c_int).cast(),
            &mut len,
        )
    };
    (result == 0 && len as usize == mem::size_of_val(&value)).then_some(value)
}

fn socket_descriptors() -> impl Iterator<Item = (RawFd, PathBuf)> {
    fs::read_dir("/proc/self/fd").unwrap().filter_map(|entry| {
        let entry = entry.unwrap();
        let fd = entry.file_name().to_str()?.parse().ok()?;
        let target = match fs::read_link(entry.path()) {
            Ok(target) => target,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
            Err(error) => panic!("read descriptor {fd}: {error}"),
        };
        // The socket inode identifies the socket even if an fd number is reused.
        target
            .as_os_str()
            .as_encoded_bytes()
            .starts_with(b"socket:[")
            .then_some((fd, target))
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_initial_tcp_and_udp_sockets_are_bound_to_loopback_device() {
    let directory = tempfile::tempdir().unwrap();
    // Test launchers can leave unrelated sockets open in this process.
    let existing_sockets: HashSet<_> = socket_descriptors().map(|(_, socket)| socket).collect();
    let session = tokio::time::timeout(
        Duration::from_secs(5),
        LocalSession::new(directory.path().into()),
    )
    .await
    .unwrap()
    .unwrap();
    let mut tcp = 0;
    let mut udp = 0;
    for (fd, socket) in socket_descriptors() {
        if existing_sockets.contains(&socket) {
            continue;
        }
        if !matches!(
            socket_option(fd, libc::SO_DOMAIN),
            Some(libc::AF_INET | libc::AF_INET6)
        ) {
            continue;
        }
        match socket_option(fd, libc::SO_TYPE) {
            Some(libc::SOCK_STREAM) => tcp += 1,
            Some(libc::SOCK_DGRAM) => udp += 1,
            _ => continue,
        }
        let mut device = [0_u8; libc::IFNAMSIZ];
        let mut len = device.len() as libc::socklen_t;
        // SAFETY: fd is borrowed, not owned/closed; buffer and length cover all
        // bytes the kernel may write. No pointer outlives this call.
        let result = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_BINDTODEVICE,
                device.as_mut_ptr().cast(),
                &mut len,
            )
        };
        assert_eq!(
            result,
            0,
            "query network socket interface: {}",
            std::io::Error::last_os_error()
        );
        assert_eq!(
            &device[..len as usize],
            b"lo\0",
            "unconfined network socket {fd} ({})",
            socket.display()
        );
    }
    assert!(tcp > 0, "must inspect the actual torrent listener");
    assert!(
        udp > 0,
        "must inspect upstream's always-created UDP tracker socket"
    );
    tokio::time::timeout(Duration::from_secs(3), session.stop())
        .await
        .unwrap();
}
