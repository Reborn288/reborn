use super::sending::{Number, number_of};
use super::titles::{MetaReply, Video, seasons_of};
use super::*;

const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

fn raw(value: serde_json::Value) -> RawStream {
    serde_json::from_value(value).unwrap()
}

#[test]
fn a_torrent_says_what_it_is() {
    let found = from_torrent(
        raw(serde_json::json!({
            "name": "Torrentio\n4k HDR",
            "title": "Dune 2160p Castellano\nDune.mkv\n👤 7 💾 20 GB",
            "infoHash": HASH.to_uppercase(), "fileIdx": 1,
        })),
        "Torrentio",
        None,
    )
    .unwrap();
    assert_eq!(found.version.quality, "2160p HDR");
    assert_eq!(found.version.audio, ["cast"]);
    assert_eq!(found.version.seeders, 7);
    assert_eq!(found.known.filename.as_deref(), Some("Dune.mkv"));
    assert!(matches!(&found.known.source, Source::Torrent { hash } if hash == HASH));
}

#[test]
fn a_pack_that_does_not_say_the_episode_is_left_out() {
    let pack = serde_json::json!({"title": "Dark S01 1080p", "infoHash": HASH});
    assert!(from_torrent(raw(pack.clone()), "x", Some((1, 2))).is_none());
    assert!(from_torrent(raw(pack), "x", None).is_some());
    let bad = serde_json::json!({"title": "x", "infoHash": "abc"});
    assert!(from_torrent(raw(bad), "x", None).is_none());
}

fn known(filename: Option<&str>, episode: Option<(u32, u32)>) -> Known {
    Known {
        source: Source::Torrent { hash: HASH.into() },
        filename: filename.map(str::to_owned),
        episode,
        tmdb: episode.into_iter().collect(),
        ready: None,
        castilian: false,
    }
}

#[test]
fn only_the_file_of_the_version_is_taken() {
    let k = known(Some("Dark S01/Dark.S01E02.mkv"), Some((1, 2)));
    assert!(k.wants("dark.s01e02.MKV"));
    assert!(k.wants("Dark.S01E02.spa.srt"));
    assert!(!k.wants("Dark.S01E03.mkv"));
    let k = known(None, Some((1, 2)));
    assert!(k.wants("Dark.1x02.mkv"));
    assert!(!k.wants("Dark.1x03.mkv"));
    assert!(known(None, None).wants("lo.que.sea.mkv"));
}

#[test]
fn spanish_first_then_the_best_picture() {
    let v = |id, audio: &[&'static str], resolution, cached, seeders| Version {
        id,
        found_in: vec![],
        release: String::new(),
        file: None,
        quality: String::new(),
        resolution,
        audio: audio.to_vec(),
        size: None,
        seeders,
        torrent: true,
        cached,
        nebula: None,
        details: None,
        declared: false,
        warnings: vec![],
    };
    let mut all = [
        v(1, &["eng"], 2160, Some(true), 900),
        v(2, &["esp"], 2160, None, 1),
        v(3, &["cast"], 720, None, 1),
        v(4, &["cast"], 1080, None, 50),
        v(5, &["cast"], 1080, Some(true), 1),
    ];
    all.sort_by_cached_key(|v| rank(v, false));
    assert_eq!(all.clone().map(|v| v.id), [5, 4, 3, 2, 1]);
    all.sort_by_cached_key(|v| rank(v, true));
    assert_eq!(all.map(|v| v.id), [1, 2, 5, 4, 3]);
}

#[test]
fn a_miss_is_forgotten_and_a_hit_is_not() {
    let mut memory = Memory::default();
    let old = Instant::now().checked_sub(MISS_TTL * 2);
    let Some(old) = old else { return }; // a computer just started
    memory.cached.insert("a".into(), (true, old));
    memory.cached.insert("b".into(), (false, old));
    memory.cached.insert("c".into(), (false, Instant::now()));
    assert_eq!(memory.cached("a"), Some(true));
    assert_eq!(memory.cached("b"), None);
    assert_eq!(memory.cached("c"), Some(false));
}

#[test]
fn the_other_episodes_of_a_pack_are_left_out() {
    let file = |hash: &str, name: &str| {
        let value = serde_json::json!({
            "title": "Dark [Cap.101_110]", "infoHash": hash,
            "behaviorHints": {"filename": name},
        });
        from_torrent(raw(value), "x", Some((1, 2))).unwrap()
    };
    let other = "f".repeat(40);
    let mut found = vec![
        file(HASH, "Dark720p_101_x.mkv"),
        file(HASH, "Dark720p_102_x.mkv"),
        file(&other, "Mentiras.mkv"),
    ];
    only_this_episode(&mut found, 1, 2);
    let names: Vec<_> = found
        .iter()
        .map(|f| f.known.filename.as_deref().unwrap())
        .collect();
    assert_eq!(names, ["Dark720p_102_x.mkv", "Mentiras.mkv"]);
}

#[test]
fn episodes_numbered_otherwise_are_found_by_their_date() {
    let day = |episode, name: &str, date: &str| serde_json::json!({"episode": episode, "name": name, "air_date": date});
    let season = |list: Vec<serde_json::Value>, have: &[u32]| -> SeasonEpisodes {
        serde_json::from_value(serde_json::json!({"episodes": list, "have": have})).unwrap()
    };
    // TMDB splits the first episode in two and has everything in one season
    let first = vec![
        day(1, "Uno", "2020-01-01"),
        day(2, "Dos", "2020-01-01"),
        day(3, "Tres", "2020-01-08"),
        day(4, "Episodio 4", "2020-03-01"),
    ];
    let tmdb = BTreeMap::from([
        (0, season(vec![day(1, "Extra", "2020-01-08")], &[])),
        (1, season(first, &[1, 2, 4])),
    ]);
    let video = |season, episode, name: &str, date: &str| -> Video {
        serde_json::from_value(serde_json::json!({
            "season": season, "episode": episode, "name": name, "released": date,
        }))
        .unwrap()
    };
    let mut seasons = seasons_of(vec![
        video(0, 1, "x", "2020-01-08"),
        video(1, 1, "One", "2020-01-01"),
        video(1, 2, "Three", "2020-01-09"),
        video(2, 1, "Four", "2020-03-01"),
        video(2, 2, "Five", "2021-03-01"),
    ]);
    assert!(numbers::relate(&mut seasons, &tmdb));
    let got: Vec<_> = seasons
        .iter()
        .flat_map(|s| &s.episodes)
        .map(|e| (e.name.as_str(), e.tmdb.clone(), e.in_reborn))
        .collect();
    let expected = [
        ("Extra", vec![(0, 1)], false),
        ("Uno / Dos", vec![(1, 1), (1, 2)], true),
        ("Tres", vec![(1, 3)], false),
        ("Four", vec![(1, 4)], true),
        ("Five", vec![], false),
    ];
    assert_eq!(got, expected);
}

#[test]
fn pelis_says_what_is_ready_and_other_addons_only_when_they_mark_it() {
    let source = |url: &str, name: &str| StreamSource {
        url: Secret::new(url),
        name: Some(name.into()),
        description: Some("📄 Una.Serie.S01E02.1080p.mkv 💾 2 GB 🇪🇸 Castellano".into()),
        filename: None,
    };
    let cached = |url, name| from_addon(source(url, name), "x", None).version.cached;
    let pelis = "https://pelis-addon.com/abc/play/1";
    assert_eq!(cached(pelis, "PeLis ⚡ 1080p"), Some(true));
    assert_eq!(cached(pelis, "PeLis 1080p"), Some(false));
    assert_eq!(cached("https://otro.example/1", "⚡ 1080p"), Some(true));
    assert_eq!(cached("https://otro.example/1", "1080p"), None);
    let found = from_addon(source(pelis, "PeLis"), "PeLis", None).version;
    assert_eq!(found.release, "Una.Serie.S01E02.1080p.mkv");
}

#[test]
fn peerflix_is_known_by_its_address_and_marks_the_language() {
    let base = |url| peerflix_base(&Secret::new(url));
    assert_eq!(
        base("https://addon.peerflix.mov/enc_abc/manifest.json").as_deref(),
        Some("https://addon.peerflix.mov/enc_abc")
    );
    assert_eq!(
        base("https://addon.peerflix.mov.malo.example/x/manifest.json"),
        None
    );
    assert_eq!(base("https://pelis-addon.com/x/manifest.json"), None);
    let marked = |title: &str| raw(serde_json::json!({"title": title}));
    assert!(marked("Dune (2024)\n🇪🇸 👤 65 💾 30.75 GB").in_spanish());
    let english = marked("Dune (2024)\n🇬🇧 👤 65 💾 30.75 GB");
    assert!(english.has_flags() && !english.in_spanish());
    assert!(!marked("Dune (2024) 👤 65").has_flags());
}

#[test]
fn an_addon_is_only_believed_when_it_says_it_is_ready() {
    let ready = |url: &str, name: &str| {
        let source = StreamSource {
            url: Secret::new(url),
            name: Some(name.into()),
            description: Some("Dune 1080p 👤 5 💾 9 GB".into()),
            filename: Some("Dune.2021.1080p.mkv".into()),
        };
        from_addon(source, "x", None).version.cached
    };
    let other = "https://torrentio.strem.fun/resolve/alldebrid/k/h/0/x.mkv";
    assert_eq!(ready(other, "[AD+] Torrentio\n1080p"), Some(true));
    assert_eq!(ready(other, "[AD download] Torrentio\n1080p"), Some(false));
    assert_eq!(ready(other, "⏳ Pulsa para prepararlo"), Some(false));
    assert_eq!(ready(other, "Torrentio\n1080p"), None);
    let own = "https://stremio.reborn.dns.army/addon/k/play/1";
    assert_eq!(ready(own, "Reborn 1080p"), Some(true));
    assert_eq!(ready(own, "⏳ Reborn 1080p"), Some(false));
}

#[test]
fn a_strange_element_does_not_spoil_the_rest() {
    let reply: Streams = serde_json::from_value(serde_json::json!({"streams": [
        {"infoHash": HASH, "fileIdx": "one"}, 7, null, {"infoHash": HASH, "title": "Dune"},
    ]}))
    .unwrap();
    assert_eq!(reply.streams.len(), 1);
    let none: Streams = serde_json::from_value(serde_json::json!({"streams": null})).unwrap();
    assert!(none.streams.is_empty());
    let meta: MetaReply = serde_json::from_value(serde_json::json!({"meta": {
        "name": "Dark", "videos": [{"season": "1"}, {"season": 1, "episode": 2}],
    }}))
    .unwrap();
    assert_eq!(meta.meta.unwrap().videos.len(), 1);
}

#[test]
fn a_file_carries_the_number_of_tmdb() {
    let with = |filename: Option<&str>, episode, tmdb: &[(u32, u32)]| Known {
        tmdb: tmdb.to_vec(),
        ..known(filename, Some(episode))
    };
    let of = |k: &[Known], name: &str, season, episodes: &[i32]| {
        number_of(k, true, name, season, episodes)
    };
    // the same numbers in both places
    let same = [with(Some("Dark.S01E02.mkv"), (1, 2), &[(1, 2)])];
    assert_eq!(of(&same, "Dark.S01E02.mkv", 1, &[2]), Number::Named);
    assert_eq!(of(&same, "Dark.S01E01E02.mkv", 1, &[1, 2]), Number::Named);
    // its name says nothing
    assert_eq!(of(&same, "Mentiras.mkv", -1, &[]), Number::Set(1, vec![2]));
    // numbered in another way
    let other = [with(None, (1, 25), &[(2, 1)])];
    let set = Number::Set(2, vec![1]);
    assert_eq!(of(&other, "Dark.S01E25.mkv", 1, &[25]), set);
    let two = [with(None, (1, 1), &[(1, 1), (1, 2)])];
    let set = Number::Set(1, vec![1, 2]);
    assert_eq!(of(&two, "Dark.S01E01.mkv", 1, &[1]), set);
    assert_eq!(
        of(&other, "Dark.S01E25E26.mkv", 1, &[25, 26]),
        Number::Unsure
    );
    // nobody knows, or it is split between two seasons
    let unknown = [with(None, (1, 25), &[])];
    assert_eq!(of(&unknown, "Dark.S01E25.mkv", 1, &[25]), Number::Unsure);
    let split = [with(None, (1, 25), &[(1, 25), (2, 1)])];
    assert_eq!(of(&split, "Dark.S01E25.mkv", 1, &[25]), Number::Unsure);
    // each file of a pack its own, and a film none
    let pack = [
        with(Some("Dark.S01E25.mkv"), (1, 25), &[(2, 1)]),
        with(Some("Dark.S01E26.mkv"), (1, 26), &[(2, 2)]),
    ];
    let second = number_of(&pack, false, "Dark.S01E26.mkv", 1, &[26]);
    assert_eq!(second, Number::Set(2, vec![2]));
    assert_eq!(of(&[known(None, None)], "Dune.mkv", -1, &[]), Number::Named);
}

#[test]
fn a_full_account_has_its_own_words() {
    let full = plain("provider temporarily unavailable: MAGNET_TOO_MANY (x)".into());
    assert_eq!(full, "links_magnets_full");
    let active = "MAGNET_TOO_MANY_ACTIVE (x)";
    assert_eq!(plain(active.into()), active);
}
