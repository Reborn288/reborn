use super::*;
use reborn_media::AudioTrack;

fn heard(list: &[(&str, f32)]) -> Vec<(String, f32)> {
    list.iter().map(|(l, p)| ((*l).to_owned(), *p)).collect()
}

#[test]
fn the_samples_vote() {
    let tag = AudioTrack {
        language: "eng".into(),
        ..AudioTrack::default()
    };
    let t = Track::new(
        0,
        &tag,
        &heard(&[("es", 0.9), ("en", 0.99), ("es", 0.7)]),
        3,
    );
    assert_eq!(t.language.as_deref(), Some("es"));
    assert_eq!((t.votes, t.samples), (2, 3));
    assert!((t.probability - 0.8).abs() < 0.001);
    assert_eq!(t.tag, "eng");
    let music = Track::new(0, &tag, &heard(&[("en", 0.3)]), 1);
    assert_eq!(music.language, None);
}

#[test]
fn reads_what_whisper_says() {
    let line = "whisper_full_with_state: auto-detected language: es (p = 0.996691)";
    assert_eq!(detected(line), Some(("es".into(), 0.996691)));
    assert_eq!(detected("nothing"), None);
}

#[test]
fn only_what_is_needed_is_extracted() {
    assert!(needed(&exe("ffmpeg")));
    assert!(needed(&exe("whisper-cli")));
    for name in [
        "avcodec-63.dll",
        "ggml-cpu-x64.dll",
        "libwhisper.so.1",
        "libggml-base.so",
    ] {
        assert!(needed(name), "{name}");
    }
    for name in [
        "ffplay.exe",
        "llama.dll",
        "SDL2.dll",
        "LICENSE.txt",
        "main.exe",
    ] {
        assert!(!needed(name), "{name}");
    }
}

#[test]
fn every_download_is_pinned() {
    let systems = [
        ("windows", "x86_64"),
        ("windows", "aarch64"),
        ("linux", "x86_64"),
        ("linux", "aarch64"),
    ];
    for (os, arch) in systems {
        for part in tools(os, arch).unwrap() {
            assert!(part.url.starts_with("https://github.com/"));
            assert_eq!(part.sha256.len(), 64);
        }
    }
    assert!(tools("macos", "aarch64").is_none());
}

/// A server with one file, and a zip holding both programs.
async fn download(data: Vec<u8>) -> String {
    let app = axum::Router::new().route("/x", axum::routing::get(move || async move { data }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/x", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    url
}

fn part(url: String, data: &[u8], pack: Pack) -> Part {
    let mut hash = ResumableSha256::new();
    hash.update(data);
    Part {
        url,
        sha256: hash.finalize_hex(),
        size: data.len() as u64,
        pack,
        disk: 1,
    }
}

async fn wait(listener: &Listener) {
    for _ in 0..200 {
        if lock(&listener.progress).running.is_none() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the download does not end");
}

#[tokio::test]
async fn installs_checks_and_removes() {
    let data = tempfile::tempdir().unwrap();
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    for name in ["ffmpeg", "whisper-cli"] {
        zip.start_file(format!("../bin/{}", exe(name)), options)
            .unwrap();
        zip.write_all(b"program").unwrap();
    }
    zip.start_file("bin/ffplay.exe", options).unwrap();
    let zip = zip.finish().unwrap().into_inner();
    let voice = b"model".to_vec();
    let parts = vec![
        part(
            download(voice.clone()).await,
            &voice,
            Pack::Plain(MODEL_FILE),
        ),
        part(download(zip.clone()).await, &zip, Pack::Zip),
    ];
    let listener = Listener::default();
    let http = reborn_providers::net_guard::guarded_client(
        reborn_providers::net_guard::NetPolicy::LOCAL_TESTING,
        "test",
    )
    .unwrap();

    // a file that is not the expected one leaves nothing behind
    let mut wrong = parts.clone();
    wrong[1].sha256 = "0".repeat(64);
    listener
        .install_parts(data.path(), http.clone(), wrong)
        .unwrap();
    wait(&listener).await;
    assert_eq!(
        listener.status(data.path()).error.as_deref(),
        Some("listen_bad_download")
    );
    assert!(!data.path().join(DIR).exists());

    listener.install_parts(data.path(), http, parts).unwrap();
    wait(&listener).await;
    let status = listener.status(data.path());
    assert_eq!(status.state, State::Ready, "{status:?}");
    assert_eq!(status.disk, 5 + 7 + 7);
    let mut files: Vec<_> = std::fs::read_dir(data.path().join(DIR))
        .unwrap()
        .map(|f| f.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    let mut wanted = vec![exe("ffmpeg"), MODEL_FILE.to_owned(), exe("whisper-cli")];
    wanted.sort();
    assert_eq!(files, wanted);

    listener.remove(data.path()).await.unwrap();
    assert!(!data.path().join(DIR).exists());
    assert_ne!(listener.status(data.path()).state, State::Ready);
}

#[test]
fn a_missing_system_library_has_its_own_message() {
    let line = "whisper-cli: error while loading shared libraries: libgomp.so.1: cannot open shared object file";
    assert_eq!(failure(line), "listen_missing_library");
    assert_eq!(failure("Invalid data found"), "listen_failed");
}
