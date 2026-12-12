#![cfg(unix)]

use std::{
    io::Write,
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

use kadr_media::{
    LocalFile, Server, ServerOptions,
    embedded::{Control, Session},
};
use tempfile::{NamedTempFile, tempdir};

async fn until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for Kadr playback"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
#[ignore = "requires FFmpeg and a real libmpv via KADR_LIBMPV"]
async fn renders_seeks_switches_tracks_and_reports_eof() {
    let files = tempdir().unwrap();
    let video = files.path().join("test.mkv");
    let metadata = files.path().join("metadata.txt");
    std::fs::write(
        &metadata,
        ";FFMETADATA1
[CHAPTER]
TIMEBASE=1/1000
START=0
END=2000
title=Opening
",
    )
    .unwrap();
    assert!(
        Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1920x1080:rate=60",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880",
                "-i",
            ])
            .arg(&metadata)
            .args([
                "-map_chapters",
                "3",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "2:a",
                "-c:v",
                "mpeg4",
                "-q:v",
                "8",
                "-threads",
                "4",
                "-c:a",
                "pcm_s16le",
                "-t",
                "4",
            ])
            .arg(&video)
            .status()
            .unwrap()
            .success()
    );
    let server = if std::env::var_os("KADR_TEST_EMBEDDED_HTTP").is_some() {
        let source = Arc::new(LocalFile::open(video.clone()).await.unwrap());
        Some(
            Server::start_with_content_type(source, ServerOptions::default(), "video/x-matroska")
                .await
                .unwrap(),
        )
    } else {
        None
    };
    let media = server
        .as_ref()
        .map(Server::private_url)
        .unwrap_or_else(|| video.to_str().unwrap().into());
    let player = Session::launch(
        media,
        Some(Duration::from_secs(1)),
        Default::default(),
        false,
        true,
        Default::default(),
    )
    .await
    .unwrap();
    let surface = player.surface();
    until(|| {
        surface.take_frame().is_some_and(|frame| {
            frame.width == 1920
                && frame.height == 1080
                && frame
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|pixel| pixel[3] == 255 && pixel[0] > 0)
        })
    })
    .await;
    until(|| {
        player.snapshot().seekable
            && player
                .snapshot()
                .position
                .is_some_and(|position| position >= 1.)
    })
    .await;
    player.control(Control::TogglePause);
    until(|| player.snapshot().paused).await;
    until(|| player.snapshot().speed == Some(1.0)).await;
    let playing = player.snapshot();
    assert!(playing.loaded);
    assert_eq!(playing.video_size, Some((1920, 1080)));
    assert_eq!(playing.chapters, vec![(0., "Opening".into())]);
    assert!(
        playing
            .buffered
            .iter()
            .all(|&(start, end)| start.is_finite() && end.is_finite() && end > start)
    );
    player.control(Control::Speed(1.25));
    until(|| player.snapshot().speed == Some(1.25)).await;
    player.control(Control::CaptionScale(1.25));
    until(|| player.snapshot().caption_scale == Some(1.25)).await;
    let alternate = playing
        .tracks
        .iter()
        .find(|track| !track.subtitle && !track.selected)
        .unwrap()
        .id;
    player.control(Control::Audio(alternate));
    until(|| {
        player
            .snapshot()
            .tracks
            .iter()
            .any(|track| !track.subtitle && track.selected && track.id == alternate)
    })
    .await;
    let mut subtitles = NamedTempFile::with_suffix(".srt").unwrap();
    writeln!(subtitles, "1\n00:00:00,000 --> 00:00:03,000\nKadr test\n").unwrap();
    player
        .subtitle(subtitles.path().into(), "Test subtitles".into())
        .unwrap();
    until(|| {
        player
            .snapshot()
            .tracks
            .iter()
            .any(|track| track.subtitle && track.selected)
    })
    .await;
    surface.set_visible(false);
    player.control(Control::Seek(2.5));
    until(|| {
        player
            .snapshot()
            .position
            .is_some_and(|position| position >= 2.4)
    })
    .await;
    assert!(surface.take_frame().is_none());
    surface.set_visible(true);
    until(|| surface.take_frame().is_some()).await;
    player.control(Control::TogglePause);
    until(|| player.snapshot().completed).await;
    assert!(!player.snapshot().failed);
    player.stop().await;
    if let Some(server) = server {
        server.shutdown().await.unwrap();
    }
}
