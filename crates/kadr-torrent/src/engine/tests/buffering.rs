use std::fs;

use sha1::{Digest, Sha1};

use super::*;

const PIECE: usize = 256 * 1024;
const FIRST: usize = 4 * PIECE + 123;
const PAD: usize = 777;
const SECOND: usize = 33 * 1024 * 1024 + 571;
const TAIL: usize = 3 * PIECE;
const SECOND_OFFSET: usize = FIRST + PAD;
const TOTAL: usize = SECOND_OFFSET + SECOND + PAD + TAIL;

struct Pack {
    prepared: PreparedTorrent,
    bytes: Bytes,
    payload: Vec<u8>,
}

impl Pack {
    fn new() -> Self {
        let mut payload: Vec<_> = (0..TOTAL)
            .map(|index| (index.wrapping_mul(17) ^ (index >> 11)) as u8)
            .collect();
        payload[FIRST..SECOND_OFFSET].fill(0);
        payload[SECOND_OFFSET + SECOND..SECOND_OFFSET + SECOND + PAD].fill(0);
        let bytes = pack_metadata(&payload);
        Self {
            prepared: PreparedTorrent::from_bytes(bytes.clone()).unwrap(),
            bytes,
            payload,
        }
    }

    async fn seed(&self, root: &Path) -> LocalSession {
        let output = root.join("pack");
        fs::create_dir(&output).unwrap();
        fs::write(output.join("episode1.bin"), &self.payload[..FIRST]).unwrap();
        fs::write(
            output.join("episode2.bin"),
            &self.payload[SECOND_OFFSET..SECOND_OFFSET + SECOND],
        )
        .unwrap();
        fs::write(output.join("tail.bin"), &self.payload[TOTAL - TAIL..]).unwrap();
        let seed = LocalSession::new(root.to_owned()).await.unwrap();
        assert!(
            seed.add_selected(self.bytes.clone(), 0, vec![], true)
                .await
                .unwrap()
                .source
                .stats()
                .finished
        );
        seed
    }
}

fn pack_metadata(payload: &[u8]) -> Bytes {
    fn string(out: &mut Vec<u8>, value: &[u8]) {
        out.extend_from_slice(format!("{}:", value.len()).as_bytes());
        out.extend_from_slice(value);
    }

    let mut output = b"d4:infod5:filesl".to_vec();
    for (name, length, padding) in [
        ("episode1.bin", FIRST, false),
        ("777", PAD, true),
        ("episode2.bin", SECOND, false),
        ("777", PAD, true),
        ("tail.bin", TAIL, false),
    ] {
        output.push(b'd');
        if padding {
            output.extend_from_slice(b"4:attr1:p");
        }
        output.extend_from_slice(format!("6:lengthi{length}e4:pathl").as_bytes());
        if padding {
            string(&mut output, b".pad");
        }
        string(&mut output, name.as_bytes());
        output.extend_from_slice(b"ee");
    }
    output.extend_from_slice(b"e4:name4:pack");
    output.extend_from_slice(format!("12:piece lengthi{PIECE}e6:pieces").as_bytes());
    let hashes: Vec<_> = payload.chunks(PIECE).flat_map(Sha1::digest).collect();
    string(&mut output, &hashes);
    output.extend_from_slice(b"7:privatei1eee");
    output.into()
}

fn leech_options(seed: &LocalSession) -> EngineOptions {
    EngineOptions {
        initial_peers: vec![seed.listen_addr()],
        upload_limit: RateLimit::Paused,
        peer_limit: 1,
        ..local_options()
    }
}

fn file_length(root: &Path, file: &str) -> u64 {
    fs::metadata(root.join("payload").join(file)).map_or(0, |metadata| metadata.len())
}

fn have_pieces(playback: &PlaybackTorrent) -> Vec<usize> {
    Api::new(playback.lease.session.clone(), None)
        .api_dump_haves(playback.handle.id().into())
        .unwrap()
        .0
        .iter_ones()
        .collect()
}

#[test]
fn rejects_zero_piece_length_and_missing_piece_hashes() {
    for bytes in [
        &b"d4:infod6:lengthi1e4:name1:x12:piece lengthi0e6:pieces20:00000000000000000000ee"[..],
        &b"d4:infod6:lengthi1e4:name1:x12:piece lengthi16384e6:pieces0:ee"[..],
    ] {
        assert!(PreparedTorrent::from_bytes(Bytes::from_static(bytes)).is_err());
    }
}

#[test]
fn coverage_uses_immutable_offsets_and_keeps_padding_and_sparse_endpoints() {
    let mut pack = Pack::new();
    let info_hash = pack.prepared.info_hash.clone();
    pack.prepared.files[0].len = 1;
    pack.prepared.total_bytes = 1;
    pack.prepared.info_hash.clear();
    assert_eq!(pack.prepared.validated_info_hash(), info_hash);
    assert!(pack.prepared.selected_file_coverage(1).is_err());
    let first = pack.prepared.selected_file_coverage(0).unwrap();
    assert_eq!(first.torrent_range, 0..(5 * PIECE) as u64);
    assert_eq!(first.files[0].file_range, 0..FIRST as u64);
    assert_eq!(first.files[0].length, FIRST as u64);
    assert_eq!(first.files[1].file_range, 0..PAD as u64);
    assert!(first.files[1].padding);
    assert_eq!(
        first.files[2].file_range,
        0..(5 * PIECE - SECOND_OFFSET) as u64
    );
    assert_eq!(first.payload_bytes(), (5 * PIECE - PAD) as u64);

    let start = pack.prepared.startup_coverage(2).unwrap();
    assert_eq!(start.torrent_range.start, (4 * PIECE) as u64);
    assert_eq!(start.files[0].file_range, (4 * PIECE) as u64..FIRST as u64);
    assert_eq!(start.files[0].length, FIRST as u64);
    assert_eq!(start.files[1].file_range, 0..PAD as u64);
    assert_eq!(
        start.files[2].file_range.end + SECOND_OFFSET as u64,
        start.torrent_range.end
    );
    let second = pack.prepared.selected_file_coverage(2).unwrap();
    assert!(start.torrent_range.end < second.torrent_range.end);
    assert_eq!(second.files[2].file_range, 0..SECOND as u64);
    assert!(second.files[3].padding);
    assert_eq!(second.files[4].file_id, 4);
    assert_eq!(
        pack.prepared
            .selected_file_coverage(4)
            .unwrap()
            .torrent_range
            .end,
        TOTAL as u64
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_hash_buffers_and_promotes_on_one_handle() {
    timeout(Duration::from_secs(30), async {
        let pack = Pack::new();
        let seed_dir = tempdir();
        let seed = pack.seed(seed_dir.path()).await;
        let root = tempdir();
        let mut options = leech_options(&seed);
        options.download_limit = RateLimit::Paused;
        let mut foreground = pack
            .prepared
            .start(0, root.path().into(), options, CancellationToken::new())
            .await
            .unwrap();
        assert!(
            foreground
                .buffer_next_file(2, CancellationToken::new())
                .await
                .unwrap_err()
                .to_string()
                .contains("foreground")
        );
        foreground
            .set_limits(RateLimit::Unlimited, RateLimit::Paused)
            .await
            .unwrap();
        let duplicate = pack
            .prepared
            .start(
                2,
                root.path().into(),
                leech_options(&seed),
                CancellationToken::new(),
            )
            .await;
        assert!(
            duplicate
                .err()
                .unwrap()
                .to_string()
                .contains("already in use")
        );
        foreground
            .wait_until_ready(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(have_pieces(&foreground), (0..5).collect::<Vec<_>>());
        assert_eq!(
            file_length(root.path(), "episode2.bin"),
            (5 * PIECE - SECOND_OFFSET) as u64
        );
        let first_source = foreground.source.clone();

        foreground
            .set_limits(RateLimit::Bps(256 * 1024), RateLimit::Paused)
            .await
            .unwrap();
        let cancel = CancellationToken::new();
        let before = file_length(root.path(), "episode2.bin");
        let (cancelled, ()) = tokio::join!(foreground.buffer_next_file(2, cancel.clone()), async {
            while file_length(root.path(), "episode2.bin") == before {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(
                &first_source.read_at(1024, 1024).await.unwrap()[..],
                &pack.payload[1024..2048]
            );
            cancel.cancel();
        },);
        assert!(cancelled.unwrap_err().to_string().contains("cancelled"));
        assert_eq!(foreground.stats().state, EngineState::Ready);
        let after = file_length(root.path(), "episode2.bin");
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(file_length(root.path(), "episode2.bin"), after);
        foreground
            .set_limits(RateLimit::Unlimited, RateLimit::Paused)
            .await
            .unwrap();

        let (ready, read) = tokio::join!(
            foreground.buffer_next_file(2, CancellationToken::new()),
            first_source.read_at(1024, 1024),
        );
        ready.unwrap();
        assert_eq!(&read.unwrap()[..], &pack.payload[1024..2048]);
        assert!(foreground.startup_ready(2).unwrap());
        let coverage = pack.prepared.startup_coverage(2).unwrap();
        let end_piece = coverage.torrent_range.end as usize / PIECE;
        assert_eq!(have_pieces(&foreground), (0..end_piece).collect::<Vec<_>>());
        assert_eq!(
            file_length(root.path(), "episode2.bin"),
            coverage.files[2].file_range.end
        );
        assert_eq!(file_length(root.path(), "tail.bin"), 0);
        assert!(!root.path().join("payload/.pad").exists());

        let handle = foreground.handle.clone();
        foreground.select_file(2).await.unwrap();
        assert!(Arc::ptr_eq(&handle, &foreground.handle));
        assert_eq!(foreground.selected_file_id(), 2);
        let prefix = foreground.source.read_at(0, 64 * 1024).await.unwrap();
        assert_eq!(
            &prefix[..],
            &pack.payload[SECOND_OFFSET..SECOND_OFFSET + prefix.len()]
        );
        foreground
            .wait_until_ready(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(foreground.stats().selected_file_bytes, SECOND as u64);
        let boundary = foreground
            .source
            .read_at(SECOND as u64 - 113, 113)
            .await
            .unwrap();
        assert_eq!(
            &boundary[..],
            &pack.payload[SECOND_OFFSET + SECOND - 113..SECOND_OFFSET + SECOND]
        );
        assert_eq!(
            file_length(root.path(), "tail.bin"),
            pack.prepared.selected_file_coverage(2).unwrap().files[4]
                .file_range
                .end
        );
        foreground.stop().await;
        seed.stop().await;
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn independent_buffer_cancels_then_resumes_with_only_startup_pieces() {
    timeout(Duration::from_secs(30), async {
        let pack = Pack::new();
        let seed_dir = tempdir();
        let seed = pack.seed(seed_dir.path()).await;
        let root = tempdir();
        let cancel = CancellationToken::new();
        let mut limited = leech_options(&seed);
        limited.download_limit = RateLimit::Bps(256 * 1024);
        let (result, ()) = tokio::join!(
            pack.prepared
                .buffer_startup(2, root.path().into(), limited, cancel.clone()),
            async {
                while file_length(root.path(), "episode2.bin") == 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                cancel.cancel();
            },
        );
        assert!(result.err().unwrap().to_string().contains("cancelled"));
        let last_length = file_length(root.path(), "episode2.bin");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(file_length(root.path(), "episode2.bin"), last_length);

        let fixture = fixture::Fixture::new(true);
        let foreground_meta = PreparedTorrent::from_bytes(fixture.torrent.clone()).unwrap();
        assert_ne!(
            foreground_meta.validated_info_hash(),
            pack.prepared.validated_info_hash()
        );
        let foreground_dir = tempdir();
        write_seed(&fixture, foreground_dir.path());
        fs::rename(
            foreground_dir.path().join("kadr-fixture"),
            foreground_dir.path().join("payload"),
        )
        .unwrap();
        let foreground = foreground_meta
            .start(
                1,
                foreground_dir.path().into(),
                leech_options(&seed),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(foreground.selected_file_ready());
        foreground.pause().await.unwrap();
        let preparation = CancellationToken::new();
        let mut buffered = pack
            .prepared
            .open_startup(
                2,
                root.path().into(),
                leech_options(&seed),
                preparation.clone(),
            )
            .await
            .unwrap();
        assert_eq!(
            buffered.source.read_at(0, 1).await.unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        let (buffer_result, read) =
            tokio::join!(buffered.buffer_next_file(2, preparation.clone()), async {
                assert!(foreground.handle.live().is_none());
                read_all(foreground.source.as_ref()).await
            },);
        buffer_result.unwrap();
        preparation.cancel();
        assert_eq!(read, fixture.selected);
        assert_eq!(foreground.stats().peers, 0);
        foreground.resume().await.unwrap();
        assert_eq!(buffered.stats().state, EngineState::Paused);
        assert!(buffered.startup_ready(2).unwrap());
        assert!(!buffered.selected_file_ready());
        let coverage = pack.prepared.startup_coverage(2).unwrap();
        assert_eq!(
            have_pieces(&buffered),
            (4..coverage.torrent_range.end as usize / PIECE).collect::<Vec<_>>()
        );
        assert_eq!(file_length(root.path(), "episode1.bin"), FIRST as u64);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let sparse = fs::metadata(root.path().join("payload/episode1.bin")).unwrap();
            assert!(sparse.blocks() * 512 < FIRST as u64 / 2);
        }
        assert_eq!(
            file_length(root.path(), "episode2.bin"),
            coverage.files[2].file_range.end
        );
        assert_eq!(file_length(root.path(), "tail.bin"), 0);
        buffered.select_file(2).await.unwrap();
        buffered
            .wait_until_ready(CancellationToken::new())
            .await
            .unwrap();
        buffered.stop().await;
        foreground.stop().await;
        seed.stop().await;
    })
    .await
    .unwrap();
}
