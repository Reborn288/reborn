use super::*;
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::json;
use std::sync::Arc;

const CODE: &str = "ABCDEFGHIJKLMNOPQRST";
const KEY: &[u8] = b"the key of this catalog, 32 long";

fn http() -> reqwest::Client {
    let policy = reborn_providers::net_guard::NetPolicy::LOCAL_TESTING;
    reborn_providers::net_guard::guarded_client_with_proxy(policy, "test", None).unwrap()
}

fn seal(key: &[u8], plain: &[u8]) -> Vec<u8> {
    let mut out = vec![7u8; 16];
    let mut body = plain.to_vec();
    let enc = mac(key, b"nbx/enc");
    ctr::Ctr128BE::<aes::Aes128>::new_from_slices(&enc[..16], &out)
        .unwrap()
        .apply_keystream(&mut body);
    out.extend(body);
    let tag = mac(&mac(key, b"nbx/mac"), &out);
    out.extend(&tag[..16]);
    out
}

fn pack(value: &Value) -> Vec<u8> {
    use std::io::Write;
    let mut zip = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    zip.write_all(value.to_string().as_bytes()).unwrap();
    let zip = zip.finish().unwrap();
    let mut out = (zip.len() as u32).to_be_bytes().to_vec();
    out.extend(zip);
    out.extend([0; 9]); // padding
    out
}

struct Site {
    pair: Ed25519KeyPair,
    files: Mutex<HashMap<String, Vec<u8>>>,
    asked: Mutex<Vec<String>>,
}

impl Site {
    fn signer(&self) -> String {
        sha256(self.pair.public_key().as_ref())[..16].to_owned()
    }

    fn sign(&self, value: &Value) -> Vec<u8> {
        let payload = value.to_string().into_bytes();
        let signature = self.pair.sign(&payload);
        json!({
            "p": BASE64.encode(&payload),
            "s": BASE64.encode(signature.as_ref()),
            "k": BASE64.encode(self.pair.public_key().as_ref()),
        })
        .to_string()
        .into_bytes()
    }

    fn put(&self, name: &str, data: Vec<u8>) {
        self.files.lock().unwrap().insert(name.into(), data);
    }

    /// Adds a part and returns what the index says of it.
    fn part(&self, name: &str, value: &Value) -> Value {
        let data = seal(KEY, &pack(value));
        let hash = sha256(&data)[..32].to_owned();
        self.put(&format!("/c/o/{name}"), data);
        json!({"n": name, "h": hash})
    }

    fn publish(&self, at: i64, compaction: i64, segments: Value, deltas: Value) {
        let titles = [
            "id",
            "title",
            "original_title",
            "year",
            "imdb_id",
            "duration_sec",
        ];
        let links = [
            "url",
            "file_size",
            "filename",
            "quality",
            "raw_quality",
            "hdr",
            "remux",
            "audio",
            "info",
            "previous_url",
            "mediainfo",
            "title_id",
            "tmdb_id",
        ];
        let movie: Vec<_> = ["id"].iter().chain(&links).collect();
        let episode: Vec<_> = movie
            .iter()
            .copied()
            .chain(&["season", "episode"])
            .collect();
        let body = json!({
            "v": 1, "g": 1, "c": compaction, "q": at, "seg": segments, "dl": deltas,
            "schema": [
                {"name": "rb_titles", "cols": titles, "seg": 100},
                {"name": "rb_movie_links", "cols": movie, "seg": 100},
                {"name": "rb_episode_links", "cols": episode, "seg": 100},
            ],
        });
        let slot = HEXLOWER.encode(&mac(CODE.as_bytes(), b"nbx/slot-id")[..6]);
        let envelope = seal(&mac(CODE.as_bytes(), b"nbx/slot-key"), KEY);
        let index = json!({
            "t": at, "w": {slot: BASE64.encode(&envelope)},
            "b": BASE64.encode(&seal(KEY, &pack(&body))),
        });
        self.put(&format!("/c/{}", self.signer()), self.sign(&index));
    }
}

async fn site() -> (Arc<Site>, Nebula) {
    let random = ring::rand::SystemRandom::new();
    let pair = Ed25519KeyPair::generate_pkcs8(&random).unwrap();
    let site = Arc::new(Site {
        pair: Ed25519KeyPair::from_pkcs8(pair.as_ref()).unwrap(),
        files: Mutex::default(),
        asked: Mutex::default(),
    });
    site.put("/key", site.sign(&json!({"c": "ABCDE-FGHIJ KLMN0-PQRST"})));
    let served = Arc::clone(&site);
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let served = Arc::clone(&served);
        async move {
            served.asked.lock().unwrap().push(uri.path().to_owned());
            let found = served.files.lock().unwrap().get(uri.path()).cloned();
            found.ok_or(axum::http::StatusCode::NOT_FOUND)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let nebula = Nebula::new(Endpoints {
        catalog: format!("{base}/c/"),
        key: format!("{base}/key"),
        archive: format!("{base}/archive"),
        signer: site.signer(),
    });
    (site, nebula)
}

fn film(id: i64, reference: &str) -> Value {
    json!([
        id, format!("nebula://{reference}"), 5_000_000_000u64, "Cosa.1080p.mkv", "FHD", null, 1, 0,
        "spa", null, "https://1fichier.com/?old#x",
        json!({"audio": [{"lang": "spa", "title": "Castellano"}, {"lang": "eng"}], "duration_sec": 6000}).to_string(),
        1, "603"
    ])
}

#[tokio::test]
async fn the_catalog_is_copied_and_then_only_what_changes() {
    let (site, nebula) = site().await;
    let temp = tempfile::tempdir().unwrap();
    let (http, data) = (http(), temp.path());
    let titles = site.part(
        "t0",
        &json!({"r": [[1, "Cosa", "Thing", 1999, "tt0133093", 6100]]}),
    );
    let films = site.part("m0", &json!({"r": [film(1, "aaaa"), film(2, "bbbb")]}));
    let mut chapter = film(1, "cccc");
    chapter
        .as_array_mut()
        .unwrap()
        .extend([json!(1), json!(10)]);
    let chapters = site.part("e0", &json!({"r": [chapter]}));
    let seg = |t: i64, part: &Value| json!({"t": t, "k": 0, "n": part["n"], "h": part["h"]});
    let all = json!([seg(0, &titles), seg(1, &films), seg(2, &chapters)]);
    site.publish(10, 1, all.clone(), json!([]));

    assert!(!nebula.status(data).ready && nebula.stale(data));
    nebula.update(&http, data, false).await.unwrap();
    let status = nebula.status(data);
    assert!(status.ready && !nebula.stale(data));
    assert_eq!(status.links, 3);
    let find = |episodes| {
        let asked = nebula.links(data, 603, episodes, Some("tt0133093".into()));
        async move { asked.await.unwrap() }
    };
    let found = find(None).await;
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].id, "aaaa");
    assert_eq!(found[0].quality, "1080p HDR");
    assert_eq!(found[0].audio, ["cast", "eng"]);
    assert_eq!(
        found[0].previous.as_deref(),
        Some("https://1fichier.com/?old")
    );
    assert!(found[0].measured && !found[0].other_title && !found[0].odd_length);
    assert!(
        found[0]
            .details
            .starts_with("Cosa (1999) · 1 h 40 min · audio spa, eng")
    );
    assert_eq!(find(Some(vec![(1, 9), (1, 10)])).await[0].id, "cccc");
    let other = nebula
        .links(data, 603, None, Some("tt1".into()))
        .await
        .unwrap();
    assert!(other[0].other_title);

    // one link removed and another added: only that is downloaded
    site.asked.lock().unwrap().clear();
    let mut change = site.part(
        "d11",
        &json!({"u": [[1, [film(3, "dddd")]]], "d": [[1, [1]]]}),
    );
    change["q"] = 11.into();
    site.publish(11, 1, all.clone(), json!([change]));
    nebula.update(&http, data, false).await.unwrap();
    assert!(site.asked.lock().unwrap().is_empty(), "not time yet");
    nebula.update(&http, data, true).await.unwrap();
    let asked = site.asked.lock().unwrap().clone();
    assert_eq!(asked, [format!("/c/{}", site.signer()), "/c/o/d11".into()]);
    let ids: Vec<_> = find(None).await.into_iter().map(|l| l.id).collect();
    assert_eq!(ids, ["bbbb", "dddd"]);

    // compacted: the range that was touched is read again, whatever its name
    site.publish(12, 2, all, json!([]));
    nebula.update(&http, data, true).await.unwrap();
    let ids: Vec<_> = find(None).await.into_iter().map(|l| l.id).collect();
    assert_eq!(ids, ["aaaa", "bbbb"]);
    // an older index is not taken
    site.publish(5, 2, json!([]), json!([]));
    let old = nebula.update(&http, data, true).await;
    assert_eq!(old, Err("nebula_invalid".into()));
    assert_eq!(find(None).await.len(), 2, "the copy stays");
    let status = nebula.status(data);
    assert_eq!(status.error.as_deref(), Some("nebula_invalid"));
    assert!(!status.updating && nebula.busy_for().is_zero());

    // the references are no longer written as they used to be: that is a
    // failure, and not a film without links
    let db = Connection::open(data.join(FILE)).unwrap();
    let changed = "UPDATE rb_movie_links SET url = 'new:' || url";
    db.execute(changed, []).unwrap();
    let links = nebula.links(data, 603, None, None).await;
    assert_eq!(links, Err("nebula_invalid".into()));
    let none = nebula.links(data, 604, None, None).await;
    assert_eq!(none, Ok(Vec::new()), "a film it does not have");
    db.execute_batch("DROP TABLE rb_movie_links").unwrap();
    assert!(nebula.links(data, 603, None, None).await.is_err());
}

#[tokio::test]
async fn a_catalog_that_fails_is_not_asked_for_again_at_once() {
    let (_site, nebula) = site().await;
    let folder = tempfile::tempdir().unwrap();
    let data = folder.path();
    // nothing is published yet
    let failed = nebula.update(&http(), data, false).await;
    assert_eq!(failed, Err("nebula_network".into()));
    let status = nebula.status(data);
    assert!(!status.ready && !status.updating);
    assert!(!nebula.stale(data), "left alone for a while");
    assert!(nebula.links(data, 603, None, None).await.is_err());
}

#[tokio::test]
async fn a_catalog_that_is_not_the_signed_one_is_refused() {
    let (site, nebula) = site().await;
    let temp = tempfile::tempdir().unwrap();
    let part = site.part("m0", &json!({"r": []}));
    let seg = json!([{"t": 1, "k": 0, "n": part["n"], "h": part["h"]}]);
    site.publish(1, 1, seg, json!([]));
    site.put("/c/o/m0", b"something else".to_vec());
    let update = || nebula.update_for_tests(temp.path());
    assert_eq!(update().await, Err("nebula_invalid".into()));
    let mut signed: Value = serde_json::from_slice(&site.files.lock().unwrap()["/key"]).unwrap();
    signed["p"] = BASE64.encode(b"{\"c\":\"AAAAAAAAAAAAAAAAAAAA\"}").into();
    site.put("/key", signed.to_string().into_bytes());
    assert_eq!(update().await, Err("nebula_invalid".into()));
    assert!(!nebula.status(temp.path()).ready);
}

impl Nebula {
    async fn update_for_tests(&self, data: &Path) -> Res<()> {
        self.update(&http(), data, true).await
    }
}

#[test]
fn languages_are_told_apart() {
    let track = |lang: &str, title: &str| json!({"lang": lang, "title": title});
    let of = |list: &[Value]| of_tracks(list);
    assert_eq!(of(&[track("spa", "Latino 5.1")]), ["lat"]);
    assert_eq!(
        of(&[track("und", "Castellano"), track("spa", "")]),
        ["cast"]
    );
    assert_eq!(of(&[track("spa", ""), track("jpn", "")]), ["esp"]);
    assert_eq!(declared("SPA/ENG"), ["esp", "eng"]);
    assert_eq!(declared(""), ["esp"]);
    assert_eq!(declared("JPN"), [""; 0]);
}

#[test]
fn only_addresses_of_1fichier_are_taken() {
    let ok = hoster_link("https://1fichier.com/?abc123&af=1#frag");
    assert_eq!(ok.as_deref(), Some("https://1fichier.com/?abc123&af=1"));
    assert!(hoster_link("https://1fichier.com.evil.test/?abc").is_none());
    assert!(hoster_link("http://1fichier.com/?abc").is_none());
    assert!(is_reference("Ab_-9") && !is_reference("a/b?c"));
}

/// Not a test: reads a copy made by another program, or the real catalog.
/// `REBORN_NEBULA=<folder> cargo test -p reborn-renamer real_catalog -- --ignored --nocapture`
#[tokio::test]
#[ignore = "downloads the real catalog"]
async fn real_catalog() {
    let folder = PathBuf::from(std::env::var("REBORN_NEBULA").unwrap());
    let nebula = Nebula::default();
    nebula.update_for_tests(&folder).await.unwrap();
    println!("{:?}", nebula.status(&folder));
    for (tmdb, episodes) in [(603, None), (238, None), (70523, Some(vec![(1, 1)]))] {
        for link in nebula.links(&folder, tmdb, episodes, None).await.unwrap() {
            println!(
                "{tmdb} {} {:?} {:?} {}",
                link.quality, link.audio, link.size, link.details
            );
        }
    }
}
