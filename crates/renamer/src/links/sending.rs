//! What is done with the chosen versions: adding them to «Subir», and giving
//! their addresses and magnets to other programs.

use super::*;

#[derive(Debug, Default, Serialize)]
pub struct SendReport {
    /// Versions whose files are in the «Subir» list.
    pub sent: Vec<u32>,
    pub failed: Vec<(u32, String)>,
    /// Files added.
    pub added: usize,
    /// Files identified as the title they were searched for.
    pub identified: usize,
    /// Of those, the ones whose episode number has to be looked at.
    pub unsure: usize,
    /// Files left out because they are not video: names.
    pub skipped: Vec<String>,
}

/// The file of a Nebula reference, from the first of its addresses that
/// AllDebrid can open. A small file is a notice in place of the video.
async fn nebula_listing(
    app: &LocalService,
    st: &LinksState,
    id: &str,
    previous: Option<&String>,
) -> Res<RemoteListing> {
    let mut links = st.lock().resolved.get(id).cloned().unwrap_or_default();
    if links.is_empty() {
        return Err("links_nebula_unresolved".into());
    }
    links.extend(previous.cloned());
    let mut seen = std::collections::HashSet::new();
    let mut error = "links_file_missing".to_owned();
    for link in links.iter().filter(|l| seen.insert(l.as_str())) {
        match app.list_remote_link(link, None).await {
            Ok(listing) if listing.files.iter().any(|f| f.file.size != nebula::DECOY) => {
                return Ok(listing);
            }
            Ok(_) => error = "links_file_missing".into(),
            Err(e) => error = e,
        }
    }
    Err(error)
}

/// The file of an addon's source. Many play a small notice in place of a video
/// that is not ready.
async fn addon_listing(app: &LocalService, source: &StreamSource) -> Res<RemoteListing> {
    let mut listing = app.list_remote_direct(source.url.expose(), None).await?;
    if listing.files.iter().all(|f| f.file.size < NOTICE) {
        return Err("links_addon_notice".into());
    }
    if let Some(filename) = &source.filename {
        listing.apply_addon_filename(filename);
    }
    Ok(listing)
}

async fn torrent_listing(app: &LocalService, hash: &str, wanted: &[Known]) -> Res<RemoteListing> {
    let link = format!("magnet:?xt=urn:btih:{hash}");
    // a film without a file name: whatever video the torrent has
    let any = wanted
        .iter()
        .any(|k| k.filename.is_none() && k.episode.is_none());
    let filter = |name: &str| any || wanted.iter().any(|k| k.wants(name));
    let listing = app.list_remote_link_only(&link, &filter).await;
    let listing = listing.map_err(plain)?;
    if listing.files.is_empty() {
        return Err("links_file_missing".into());
    }
    Ok(listing)
}

/// The number a file has to carry in «Subir», where TMDB's are used.
#[derive(Debug, PartialEq)]
pub(super) enum Number {
    /// The one its name says.
    Named,
    Set(u32, Vec<u32>),
    /// Somebody has to look at it.
    Unsure,
}

/// `known`: the versions sent together. `season` and `episodes`: what the
/// name of the file was read as.
pub(super) fn number_of(
    known: &[Known],
    alone: bool,
    name: &str,
    season: i32,
    episodes: &[i32],
) -> Number {
    let its: Vec<&Known> = match known {
        [one] if alone => vec![one],
        _ => known.iter().filter(|k| k.wants(name)).collect(),
    };
    let mut asked: Vec<_> = its.iter().filter_map(|k| k.episode).collect();
    asked.sort_unstable();
    asked.dedup();
    let Some((first, _)) = asked.first().copied() else {
        return Number::Named; // a film
    };
    if its.iter().any(|k| k.tmdb.is_empty()) {
        return Number::Unsure;
    }
    let mut tmdb: Vec<_> = its.iter().flat_map(|k| k.tmdb.iter().copied()).collect();
    tmdb.sort_unstable();
    tmdb.dedup();
    let read = |(s, e): &(u32, u32)| season == *s as i32 && episodes.contains(&(*e as i32));
    if tmdb == asked && (parse::says_an_episode(name) || asked.iter().all(read)) {
        return Number::Named;
    }
    // it has more episodes than were asked for, numbered in another way
    let more = season == first as i32 && episodes.len() > asked.len();
    let season = tmdb[0].0;
    if more || tmdb.iter().any(|(s, _)| *s != season) {
        return Number::Unsure;
    }
    Number::Set(season, tmdb.into_iter().map(|(_, e)| e).collect())
}

/// Adds the chosen versions to the «Subir» list, without starting them. The
/// episodes chosen from the same pack are added together.
pub async fn send(
    app: &LocalService,
    renamer: &RenamerState,
    st: &LinksState,
    ids: Vec<u32>,
    kind: Kind,
    tmdb_id: Option<u64>,
) -> Res<SendReport> {
    if ids.is_empty() || ids.len() > MAX_SEND {
        return Err("links_too_many".into());
    }
    let mode = match kind {
        Kind::Movie => ScanMode::Movies,
        Kind::Series => ScanMode::Tv,
    };
    // all of them are looked up before anything is added
    let mut groups: Vec<(Vec<u32>, Vec<Known>)> = Vec::new();
    let mut packs: HashMap<String, usize> = HashMap::new();
    for id in ids {
        let known = st.known(id)?;
        if let Source::Torrent { hash } = &known.source {
            let at = *packs.entry(hash.clone()).or_insert(groups.len());
            if let Some(group) = groups.get_mut(at) {
                group.0.push(id);
                group.1.push(known);
                continue;
            }
        }
        groups.push((vec![id], vec![known]));
    }
    let mut report = SendReport::default();
    let mut added = Vec::new();
    let mut castilian = Vec::new();
    let mut numbers = Vec::new();
    for (ids, known) in groups {
        let listing = match &known[0].source {
            Source::Torrent { hash } => torrent_listing(app, hash, &known).await,
            Source::Addon(source) => addon_listing(app, source).await,
            Source::Nebula { id, previous } => nebula_listing(app, st, id, previous.as_ref()).await,
        };
        let result = match listing {
            Ok(listing) => upload::add_prepared(renamer, listing, mode).await,
            Err(e) => Err(plain(e)),
        };
        let r = match result {
            Ok(r) if r.added_ids.is_empty() => {
                report.skipped.extend(r.skipped);
                Err("links_nothing_added".to_owned())
            }
            other => other,
        };
        let r = match r {
            Ok(r) => r,
            Err(why) => {
                let failed = ids.into_iter().map(|id| (id, why.clone()));
                report.failed.extend(failed);
                continue;
            }
        };
        if known.iter().all(|k| k.castilian) {
            castilian.extend(&r.added_ids);
        }
        let alone = r.added_ids.len() == 1;
        for item in r.state.items.iter() {
            if r.added_ids.contains(&item.id) {
                let name = &item.original;
                let number = number_of(&known, alone, name, item.season, &item.episodes);
                numbers.push((item.id, number));
            }
        }
        added.extend(r.added_ids);
        report.sent.extend(ids);
    }
    report.added = added.len();
    if !castilian.is_empty() {
        // only where the file itself does not say its languages
        let _ = renamer
            .set_upload_languages(castilian, vec!["spa".into()], false)
            .await;
    }
    if let Some(tmdb) = tmdb_id {
        // before it is identified, which asks for the names of those seasons
        for (id, number) in numbers {
            match number {
                Number::Named => {}
                Number::Unsure => report.unsure += 1,
                Number::Set(season, episodes) => {
                    let episodes = episodes.into_iter().map(|e| e as i32).collect();
                    let scope = Some("upload".into());
                    let set = renamer
                        .set_episode(id, season as i32, episodes, scope)
                        .await;
                    report.unsure += usize::from(set.is_err());
                }
            }
        }
        report.identified = renamer.identify_as(&added, media_kind(kind), tmdb).await;
    }
    Ok(report)
}

// ───────────── addresses ─────────────

#[derive(Debug, Serialize)]
pub struct Direct {
    pub url: String,
    pub name: String,
    pub size: u64,
}

/// The files of a version. A torrent has to be on AllDebrid: this never
/// makes it download one.
async fn listing_of(app: &LocalService, st: &LinksState, id: u32) -> Res<RemoteListing> {
    let known = st.known(id)?;
    match &known.source {
        Source::Torrent { hash } => {
            if check(app, st, vec![id]).await?.get(&id) != Some(&true) {
                return Err("links_not_cached".into());
            }
            torrent_listing(app, hash, std::slice::from_ref(&known)).await
        }
        Source::Addon(source) => addon_listing(app, source).await,
        Source::Nebula { id, previous } => nebula_listing(app, st, id, previous.as_ref()).await,
    }
}

/// The address the video of a version is downloaded from. It is made with
/// the account, and the connection, of this computer.
pub async fn direct(app: &LocalService, st: &LinksState, id: u32) -> Res<Direct> {
    let listing = listing_of(app, st, id).await?;
    let video = listing
        .files
        .iter()
        .max_by_key(|f| f.file.size)
        .ok_or("links_file_missing")?;
    let url = match &listing.origin {
        RemoteOrigin::Direct { .. } => match st.known(id)?.source {
            // its own address may carry the keys of the addon
            Source::Addon(source) => app
                .stremio_client()
                .await?
                .final_address(&source.url)
                .await
                .map_err(|e| e.to_string())?,
            _ => return Err("links_file_missing".into()),
        },
        _ if video.file.archive.is_some() => return Err("links_in_archive".into()),
        _ => {
            let link = video.file.source_file_id.as_deref();
            app.alldebrid_url(link.ok_or("links_file_missing")?).await?
        }
    };
    Ok(Direct {
        url,
        name: video.file.name.clone(),
        size: video.file.size,
    })
}

/// The magnets of these versions; those that are not torrents have none.
pub fn magnets(st: &LinksState, ids: Vec<u32>) -> Res<BTreeMap<u32, String>> {
    if ids.len() > MAX_VERSIONS {
        return Err("links_too_many".into());
    }
    let mut found = BTreeMap::new();
    for id in ids {
        let known = st.known(id)?;
        if let Source::Torrent { hash } = known.source {
            let mut magnet = format!("magnet:?xt=urn:btih:{hash}");
            if let Some(name) = known.filename {
                let name: String = url::form_urlencoded::byte_serialize(name.as_bytes()).collect();
                magnet += &format!("&dn={}", name.replace('+', "%20"));
            }
            found.insert(id, magnet);
        }
    }
    Ok(found)
}
