//! Nebula's public catalog of 1fichier links, by TMDB id.
//!
//! The catalog is a signed index with the list of its parts: ranges of rows
//! of each table (segments) and later changes (deltas). Every part is an
//! encrypted envelope whose key comes from the signed key of the day. A copy
//! is kept in SQLite and only what changed is downloaded.
//!
//! The catalog holds references. The real address of one is asked for by the
//! interface, from the computer of who uses it: the service does not serve
//! server addresses, and limits how many are asked for.

use super::parse;
use aes::cipher::{KeyIvInit, StreamCipher};
use data_encoding::{BASE64, HEXLOWER};
use reborn_worker::service::Res;
use ring::{digest, hmac};
use rusqlite::{Connection, OpenFlags, params_from_iter};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const FILE: &str = "nebula.sqlite";
/// How often a newer catalog is looked for.
const EVERY: u64 = 3 * 3600;
/// After a failure of the network, how long until the next try. A catalog that
/// is not understood waits for [`EVERY`]: it is a big download for nothing.
const RETRY: u64 = 10 * 60;
const MAX_PART: usize = 64 * 1024 * 1024;
const MAX_ARCHIVE: u64 = 512 * 1024 * 1024;
/// From this many parts on, the whole archive is one download instead of many.
const ARCHIVE_FROM: usize = 5;
const TIMEOUT: Duration = Duration::from_secs(300);
/// A file of exactly this size is a notice, not the video.
pub const DECOY: u64 = 20 * 1024 * 1024;

#[derive(Clone)]
pub struct Endpoints {
    pub catalog: String,
    pub key: String,
    pub archive: String,
    /// The first 16 digits of the SHA-256 of the key that signs it.
    pub signer: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        let site = "https://gitlab.com/NoSoyManiac";
        Self {
            catalog: format!("{site}/mipal2027/-/raw/main/"),
            key: format!("{site}/nebula-kodi-addon/-/raw/keys/key.json"),
            archive: format!("{site}/mipal2027/-/archive/main/mipal2027-main.tar.gz"),
            signer: "ccaac3cf9cef6032".into(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Status {
    pub ready: bool,
    pub updating: bool,
    pub links: u64,
    /// Unix seconds of the last update that worked.
    pub updated: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Default)]
pub struct Nebula {
    endpoints: Endpoints,
    status: Mutex<Status>,
    /// Not before this moment, after the last try.
    not_before: Mutex<u64>,
    began: Mutex<Option<Instant>>,
    turn: tokio::sync::Mutex<()>,
}

/// One link of the catalog.
#[derive(Debug, PartialEq)]
pub struct Link {
    /// The public id of the reference.
    pub id: String,
    pub previous: Option<String>,
    pub filename: Option<String>,
    pub quality: String,
    pub audio: Vec<&'static str>,
    pub size: Option<u64>,
    /// `Title (2020) · 1 h 40 min · audio esp, eng · …`
    pub details: String,
    /// The IMDb id it was filed under is another one.
    pub other_title: bool,
    /// It lasts much less, or more, than the film.
    pub odd_length: bool,
    /// The languages were read from the file, not told by who uploaded it.
    pub measured: bool,
    pub episode: Option<(u32, u32)>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn bad<E>(_: E) -> String {
    "nebula_invalid".to_owned()
}

fn number(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n
            .as_i64()
            .unwrap_or_else(|| n.as_f64().unwrap_or(0.0) as i64),
        Value::String(s) => s.trim().parse().unwrap_or(0),
        Value::Bool(b) => i64::from(*b),
        _ => 0,
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_owned(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

// ───────────── envelopes ─────────────

fn mac(key: &[u8], message: &[u8]) -> Vec<u8> {
    let key = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::sign(&key, message).as_ref().to_vec()
}

fn sha256(data: &[u8]) -> String {
    HEXLOWER.encode(digest::digest(&digest::SHA256, data).as_ref())
}

/// The content of a signed document, once its signature is right.
fn signed(raw: &[u8], signer: &str) -> Res<Value> {
    #[derive(Deserialize)]
    struct Signed {
        p: String,
        s: String,
        k: String,
    }
    let doc: Signed = serde_json::from_slice(raw).map_err(bad)?;
    let bytes = |s: &str| BASE64.decode(s.as_bytes()).map_err(bad);
    let (payload, signature, key) = (bytes(&doc.p)?, bytes(&doc.s)?, bytes(&doc.k)?);
    if sha256(&key).get(..16) != Some(signer) {
        return Err("nebula_invalid".into());
    }
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key)
        .verify(&payload, &signature)
        .map_err(bad)?;
    serde_json::from_slice(&payload).map_err(bad)
}

fn open(key: &[u8], envelope: &[u8]) -> Res<Vec<u8>> {
    if envelope.len() < 32 {
        return Err("nebula_invalid".into());
    }
    let (body, tag) = envelope.split_at(envelope.len() - 16);
    let expected = mac(&mac(key, b"nbx/mac"), body);
    // both come from data already signed or named by its hash
    if expected.get(..16) != Some(tag) {
        return Err("nebula_invalid".into());
    }
    let (iv, cipher) = body.split_at(16);
    let mut plain = cipher.to_vec();
    let key = mac(key, b"nbx/enc");
    ctr::Ctr128BE::<aes::Aes128>::new_from_slices(&key[..16], iv)
        .map_err(bad)?
        .apply_keystream(&mut plain);
    Ok(plain)
}

fn unpack(plain: &[u8]) -> Res<Value> {
    let (len, rest) = plain.split_first_chunk::<4>().ok_or("nebula_invalid")?;
    let body = rest
        .get(..u32::from_be_bytes(*len) as usize)
        .ok_or("nebula_invalid")?;
    let mut json = Vec::new();
    flate2::read::ZlibDecoder::new(body)
        .take(1 << 30)
        .read_to_end(&mut json)
        .map_err(bad)?;
    serde_json::from_slice(&json).map_err(bad)
}

/// The code of the day as it is used: 20 letters of base 32.
fn code_of(doc: &Value) -> Res<String> {
    let code: String = text(&doc["c"])
        .to_uppercase()
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| match c {
            '0' => 'O',
            '1' => 'I',
            '8' => 'B',
            c => c,
        })
        .collect();
    let valid = |c: char| c.is_ascii_uppercase() || ('2'..='7').contains(&c);
    if code.len() == 20 && code.chars().all(valid) {
        Ok(code)
    } else {
        Err("nebula_invalid".into())
    }
}

/// `None` when the code does not open this index: it is another day's.
fn index(raw: &[u8], signer: &str, code: &str) -> Res<Option<(i64, Value, Vec<u8>)>> {
    let head = signed(raw, signer)?;
    let slot = HEXLOWER.encode(&mac(code.as_bytes(), b"nbx/slot-id")[..6]);
    let Some(envelope) = head["w"][&slot].as_str() else {
        return Ok(None);
    };
    let bytes = |s: &str| BASE64.decode(s.as_bytes()).map_err(bad);
    let key = open(&mac(code.as_bytes(), b"nbx/slot-key"), &bytes(envelope)?)?;
    let body = unpack(&open(&key, &bytes(head["b"].as_str().unwrap_or(""))?)?)?;
    Ok(Some((number(&head["t"]), body, key)))
}

// ───────────── the local copy ─────────────

#[derive(Debug, Clone, Deserialize)]
struct Table {
    name: String,
    cols: Vec<String>,
    /// Rows in each range.
    seg: i64,
}

#[derive(Debug, Clone, Deserialize)]
struct Segment {
    t: usize,
    k: i64,
    n: String,
    h: String,
}

#[derive(Debug, Clone, Deserialize)]
struct Delta {
    q: i64,
    n: String,
    h: String,
}

/// What has to be done to turn the local copy into the published one.
struct Plan {
    from_scratch: bool,
    segments: Vec<Segment>,
    removed: Vec<String>,
    deltas: Vec<Delta>,
    names: BTreeMap<String, String>,
    dirty: BTreeSet<String>,
}

fn plan(body: &Value, local: &HashMap<String, String>, signer: &str) -> Res<Plan> {
    let get = |k: &str| local.get(k).map(String::as_str).unwrap_or_default();
    let same = get("signer") == signer
        && get("generation") == text(&body["g"])
        && get("version") == text(&body["v"]);
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    let mut dirty = BTreeSet::new();
    if same {
        names = serde_json::from_str(get("segments")).unwrap_or_default();
        dirty = serde_json::from_str(get("dirty")).unwrap_or_default();
    }
    let all: Vec<Segment> = serde_json::from_value(body["seg"].clone()).map_err(bad)?;
    let mut deltas: Vec<Delta> = match &body["dl"] {
        Value::Null => Vec::new(),
        list => serde_json::from_value(list.clone()).map_err(bad)?,
    };
    let key = |s: &Segment| format!("{}:{}", s.t, s.k);
    let compacted = !same || get("compaction") != text(&body["c"]);
    let segments: Vec<Segment> = all
        .iter()
        .filter(|s| names.get(&key(s)) != Some(&s.n) || compacted && dirty.contains(&key(s)))
        .cloned()
        .collect();
    if compacted {
        dirty.clear();
    } else {
        let last: i64 = get("delta").parse().unwrap_or(0);
        deltas.retain(|d| d.q > last);
    }
    let wanted: BTreeSet<String> = all.iter().map(key).collect();
    let removed: Vec<String> = names
        .keys()
        .filter(|k| !wanted.contains(*k))
        .cloned()
        .collect();
    names.retain(|k, _| wanted.contains(k));
    for s in &segments {
        names.insert(key(s), s.n.clone());
        dirty.remove(&key(s));
    }
    deltas.sort_by_key(|d| d.q);
    Ok(Plan {
        from_scratch: !same,
        segments,
        removed,
        deltas,
        names,
        dirty,
    })
}

fn word(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn create(db: &Connection, tables: &[Table]) -> Res<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT)")
        .map_err(bad)?;
    for t in tables {
        if t.cols.is_empty() || t.seg < 1 || !word(&t.name) || !t.cols.iter().all(|c| word(c)) {
            return Err("nebula_invalid".into());
        }
        let mut columns = format!("\"{}\" INTEGER PRIMARY KEY", t.cols[0]);
        for c in &t.cols[1..] {
            columns += &format!(", \"{c}\"");
        }
        db.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS \"{}\" ({columns})",
            t.name
        ))
        .map_err(bad)?;
        for c in &t.cols[1..] {
            // a column added later; it fails when it is there already
            let _ = db.execute_batch(&format!("ALTER TABLE \"{}\" ADD COLUMN \"{c}\"", t.name));
        }
    }
    Ok(())
}

fn insert(db: &Connection, t: &Table, rows: &[Value]) -> Res<()> {
    use rusqlite::types::Value as Sql;
    let columns: Vec<String> = t.cols.iter().map(|c| format!("\"{c}\"")).collect();
    let marks = vec!["?"; t.cols.len()].join(", ");
    let mut statement = db
        .prepare_cached(&format!(
            "INSERT OR REPLACE INTO \"{}\" ({}) VALUES ({marks})",
            t.name,
            columns.join(", ")
        ))
        .map_err(bad)?;
    for row in rows {
        let row = row.as_array().ok_or("nebula_invalid")?;
        let values = (0..t.cols.len()).map(|i| match row.get(i) {
            None | Some(Value::Null) => Sql::Null,
            Some(Value::Bool(b)) => Sql::Integer(i64::from(*b)),
            Some(Value::Number(n)) => n
                .as_i64()
                .map_or_else(|| Sql::Real(n.as_f64().unwrap_or(0.0)), Sql::Integer),
            Some(Value::String(s)) => Sql::Text(s.clone()),
            Some(other) => Sql::Text(other.to_string()),
        });
        statement.execute(params_from_iter(values)).map_err(bad)?;
    }
    Ok(())
}

fn drop_range(db: &Connection, tables: &[Table], table: usize, range: i64) -> Res<()> {
    let t = tables.get(table).ok_or("nebula_invalid")?;
    db.execute(
        &format!(
            "DELETE FROM \"{0}\" WHERE \"{1}\" >= ? AND \"{1}\" < ?",
            t.name, t.cols[0]
        ),
        [
            range.saturating_mul(t.seg),
            range.saturating_add(1).saturating_mul(t.seg),
        ],
    )
    .map_err(bad)?;
    Ok(())
}

fn read_only(path: &Path) -> Option<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .ok()
        .filter(|_| path.is_file())
}

fn meta(path: &Path) -> HashMap<String, String> {
    let read = || -> rusqlite::Result<HashMap<String, String>> {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut statement = db.prepare("SELECT key, value FROM meta")?;
        statement
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    };
    read().unwrap_or_default()
}

/// Writes the new copy beside the old one and swaps them at the end.
fn apply(
    path: &Path,
    body: &Value,
    mut plan: Plan,
    key: &[u8],
    parts: &HashMap<String, PathBuf>,
    mut keep: Vec<(&'static str, String)>,
) -> Res<()> {
    let tables: Vec<Table> = serde_json::from_value(body["schema"].clone()).map_err(bad)?;
    let new = path.with_extension("new");
    let _ = std::fs::remove_file(&new);
    if !plan.from_scratch {
        std::fs::copy(path, &new).map_err(|_| "nebula_disk")?;
    }
    let result = (|| {
        let mut db = Connection::open(&new).map_err(|_| "nebula_disk")?;
        db.execute_batch("PRAGMA synchronous = OFF; PRAGMA journal_mode = MEMORY")
            .map_err(bad)?;
        let db = db.transaction().map_err(bad)?;
        create(&db, &tables)?;
        let part = |name: &str| -> Res<Value> {
            let raw = std::fs::read(parts.get(name).ok_or("nebula_invalid")?).map_err(bad)?;
            unpack(&open(key, &raw)?)
        };
        for k in &plan.removed {
            let (t, n) = k.split_once(':').ok_or("nebula_invalid")?;
            drop_range(
                &db,
                &tables,
                t.parse().map_err(bad)?,
                n.parse().map_err(bad)?,
            )?;
        }
        for s in &plan.segments {
            drop_range(&db, &tables, s.t, s.k)?;
            let rows = part(&s.n)?;
            insert(
                &db,
                &tables[s.t],
                rows["r"].as_array().ok_or("nebula_invalid")?,
            )?;
        }
        for d in &plan.deltas {
            let change = part(&d.n)?;
            let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
            for up in list(&change["u"]) {
                let i = number(&up[0]) as usize;
                let t = tables.get(i).ok_or("nebula_invalid")?;
                let rows = list(&up[1]);
                insert(&db, t, &rows)?;
                plan.dirty.extend(
                    rows.iter()
                        .map(|r| format!("{i}:{}", number(&r[0]).div_euclid(t.seg))),
                );
            }
            for down in list(&change["d"]) {
                let i = number(&down[0]) as usize;
                let t = tables.get(i).ok_or("nebula_invalid")?;
                for id in list(&down[1]) {
                    let sql = format!("DELETE FROM \"{}\" WHERE \"{}\" = ?", t.name, t.cols[0]);
                    db.execute(&sql, [number(&id)]).map_err(bad)?;
                    plan.dirty
                        .insert(format!("{i}:{}", number(&id).div_euclid(t.seg)));
                }
            }
        }
        db.execute_batch(
            "CREATE INDEX IF NOT EXISTS i_movie ON rb_movie_links (tmdb_id);
             CREATE INDEX IF NOT EXISTS i_episode ON rb_episode_links (tmdb_id, season, episode);",
        )
        .map_err(bad)?;
        keep.extend([
            ("generation", text(&body["g"])),
            ("version", text(&body["v"])),
            ("compaction", text(&body["c"])),
            ("delta", text(&body["q"])),
            ("segments", serde_json::to_string(&plan.names).map_err(bad)?),
            ("dirty", serde_json::to_string(&plan.dirty).map_err(bad)?),
        ]);
        save(&db, &keep)?;
        db.commit().map_err(|_| "nebula_disk")?;
        Ok::<_, String>(())
    })();
    let result =
        result.and_then(|()| std::fs::rename(&new, path).map_err(|_| "nebula_disk".to_owned()));
    if result.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    result
}

fn save(db: &Connection, values: &[(&'static str, String)]) -> Res<()> {
    for (key, value) in values {
        db.execute(
            "INSERT OR REPLACE INTO meta VALUES (?, ?)",
            [*key, value.as_str()],
        )
        .map_err(|_| "nebula_disk")?;
    }
    Ok(())
}

// ───────────── updating ─────────────

async fn download(http: &reqwest::Client, url: &str) -> Res<Vec<u8>> {
    let failed = |_| "nebula_network".to_owned();
    let mut reply = http
        .get(url)
        .timeout(TIMEOUT)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(failed)?;
    let mut data = Vec::new();
    while let Some(chunk) = reply.chunk().await.map_err(failed)? {
        if data.len() + chunk.len() > MAX_PART {
            return Err("nebula_invalid".into());
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

/// The parts of the whole archive that are wanted, each in its file.
async fn from_archive(
    http: &reqwest::Client,
    url: &str,
    wanted: BTreeSet<String>,
    folder: PathBuf,
) -> Res<()> {
    use std::io::Write;
    let failed = |_| "nebula_network".to_owned();
    let mut reply = http
        .get(url)
        .timeout(TIMEOUT)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(failed)?;
    let packed = folder.join("archive.tar.gz");
    let mut file = std::fs::File::create(&packed).map_err(|_| "nebula_disk")?;
    let mut total = 0;
    while let Some(chunk) = reply.chunk().await.map_err(failed)? {
        total += chunk.len() as u64;
        if total > MAX_ARCHIVE {
            return Err("nebula_invalid".into());
        }
        file.write_all(&chunk).map_err(|_| "nebula_disk")?;
    }
    drop(file);
    tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(&packed).map_err(|_| "nebula_disk")?;
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
        for entry in tar.entries().map_err(bad)? {
            let entry = entry.map_err(bad)?;
            let path = entry.path().map_err(bad)?.to_string_lossy().into_owned();
            // `<repository>/o/<name>`
            let name = path.split('/').skip(1).collect::<Vec<_>>();
            if let ["o", name] = name[..]
                && wanted.contains(name)
                && word(name)
            {
                let mut data = Vec::new();
                entry
                    .take(MAX_PART as u64)
                    .read_to_end(&mut data)
                    .map_err(bad)?;
                std::fs::write(folder.join(name), data).map_err(|_| "nebula_disk")?;
            }
        }
        Ok(())
    })
    .await
    .map_err(bad)?
}

impl Nebula {
    pub fn new(endpoints: Endpoints) -> Self {
        Self {
            endpoints,
            ..Self::default()
        }
    }

    fn lock(&self) -> MutexGuard<'_, Status> {
        self.status.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn status(&self, data: &Path) -> Status {
        let mut status = self.lock().clone();
        let meta = meta(&data.join(FILE));
        status.ready = !meta.is_empty();
        let get = |k: &str| meta.get(k).and_then(|v| v.parse().ok()).unwrap_or(0);
        status.updated = get("updated");
        status.links = get("links");
        status
    }

    /// Whether it is time to look for a newer catalog.
    pub fn stale(&self, data: &Path) -> bool {
        let status = self.status(data);
        let not_before = *self.not_before.lock().unwrap_or_else(|e| e.into_inner());
        !status.updating && now() > status.updated + EVERY && now() > not_before
    }

    /// How long the update under way has been going on.
    pub fn busy_for(&self) -> Duration {
        let began = *self.began.lock().unwrap_or_else(|e| e.into_inner());
        began.map_or(Duration::ZERO, |began| began.elapsed())
    }

    /// Brings the local copy up to date. One at a time: who arrives while it
    /// is under way waits for it.
    pub async fn update(&self, http: &reqwest::Client, data: &Path, force: bool) -> Res<()> {
        let _turn = self.turn.lock().await;
        if !force && !self.stale(data) {
            return Ok(());
        }
        /// However it ends, it is no longer updating.
        struct Working<'a>(&'a Nebula);
        impl Drop for Working<'_> {
            fn drop(&mut self) {
                self.0.lock().updating = false;
                *self.0.began.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
        }
        *self.began.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        self.lock().updating = true;
        let working = Working(self);
        let result = self.bring(http, &data.join(FILE)).await;
        let wait = match &result {
            Err(error) if error == "nebula_invalid" => EVERY,
            _ => RETRY,
        };
        *self.not_before.lock().unwrap_or_else(|e| e.into_inner()) = now() + wait;
        self.lock().error = result.as_ref().err().cloned();
        drop(working);
        if let Err(error) = &result {
            tracing::warn!(%error, "the Nebula catalog could not be updated");
        }
        result
    }

    async fn code(&self, http: &reqwest::Client) -> Res<String> {
        let url = format!("{}?_={}", self.endpoints.key, now() / 60);
        code_of(&signed(
            &download(http, &url).await?,
            &self.endpoints.signer,
        )?)
    }

    async fn bring(&self, http: &reqwest::Client, path: &Path) -> Res<()> {
        let e = &self.endpoints;
        let local = meta(path);
        let url = format!("{}{}?_={}", e.catalog, e.signer, now() / 60);
        let raw = download(http, &url).await?;
        let mut code = match local.get("code") {
            Some(code) => code.clone(),
            None => self.code(http).await?,
        };
        let mut opened = index(&raw, &e.signer, &code)?;
        if opened.is_none() {
            code = self.code(http).await?;
            opened = index(&raw, &e.signer, &code)?;
        }
        let (published, body, key) = opened.ok_or("nebula_invalid")?;
        let mine = local.get("published").and_then(|v| v.parse().ok());
        if mine.is_some_and(|mine: i64| published < mine) {
            return Err("nebula_invalid".into()); // an old one served again
        }
        let plan = plan(&body, &local, &e.signer)?;
        let keep = vec![
            ("signer", e.signer.clone()),
            ("code", code),
            ("published", published.to_string()),
            ("updated", now().to_string()),
        ];
        let names: BTreeMap<String, String> = plan
            .segments
            .iter()
            .map(|s| (s.n.clone(), s.h.clone()))
            .chain(plan.deltas.iter().map(|d| (d.n.clone(), d.h.clone())))
            .collect();
        if !plan.from_scratch && names.is_empty() && plan.removed.is_empty() {
            let db = Connection::open(path).map_err(|_| "nebula_disk")?;
            return save(&db, &keep);
        }
        let folder = path.parent().ok_or("nebula_disk")?;
        std::fs::create_dir_all(folder).map_err(|_| "nebula_disk")?;
        let work = tempfile::tempdir_in(folder).map_err(|_| "nebula_disk")?;
        if names.len() >= ARCHIVE_FROM {
            let wanted = names.keys().cloned().collect();
            // whatever is missing is downloaded on its own below
            let _ = from_archive(http, &e.archive, wanted, work.path().to_owned()).await;
        }
        let mut parts = HashMap::new();
        for (name, hash) in names {
            if !word(&name) {
                return Err("nebula_invalid".into());
            }
            let file = work.path().join(&name);
            let good = |data: &[u8]| sha256(data).get(..32) == Some(hash.as_str());
            if !std::fs::read(&file).is_ok_and(|data| good(&data)) {
                let data = download(http, &format!("{}o/{name}", e.catalog)).await?;
                if !good(&data) {
                    return Err("nebula_invalid".into());
                }
                std::fs::write(&file, data).map_err(|_| "nebula_disk")?;
            }
            parts.insert(name, file);
        }
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || {
            let _work = work; // removed when it is done
            apply(&path, &body, plan, &key, &parts, keep)?;
            let db = Connection::open(&path).map_err(|_| "nebula_disk")?;
            let links: i64 = db
                .query_row(
                    "SELECT (SELECT COUNT(*) FROM rb_movie_links) + (SELECT COUNT(*) FROM rb_episode_links)",
                    [],
                    |r| r.get(0),
                )
                .map_err(bad)?;
            save(&db, &[("links", links.to_string())])
        })
        .await
        .map_err(bad)?
    }

    /// The links of a film, or of the episodes given with TMDB's numbers.
    pub async fn links(
        &self,
        data: &Path,
        tmdb: u64,
        episodes: Option<Vec<(u32, u32)>>,
        imdb: Option<String>,
    ) -> Res<Vec<Link>> {
        let path = data.join(FILE);
        tokio::task::spawn_blocking(move || {
            let db = read_only(&path).ok_or("nebula_disk")?;
            let (rows, links) =
                find(&db, tmdb, episodes.as_deref(), imdb.as_deref()).map_err(bad)?;
            if rows > 0 && links.is_empty() {
                // none is as they used to be: say so, not that there are none
                return Err("nebula_invalid".into());
            }
            Ok(links)
        })
        .await
        .map_err(bad)?
    }
}

// ───────────── looking up ─────────────

fn find(
    db: &Connection,
    tmdb: u64,
    episodes: Option<&[(u32, u32)]>,
    imdb: Option<&str>,
) -> rusqlite::Result<(usize, Vec<Link>)> {
    let columns = "l.url, l.file_size, l.filename, l.quality, l.raw_quality, l.hdr, l.remux, \
        l.audio, l.info, l.previous_url, l.mediainfo, t.title, t.original_title, t.year, \
        t.imdb_id, t.duration_sec";
    let table = match episodes {
        None => "rb_movie_links",
        Some(_) => "rb_episode_links",
    };
    let and = match episodes {
        None => "",
        Some(_) => "AND l.season = ? AND l.episode = ?",
    };
    let mut statement = db.prepare(&format!(
        "SELECT {columns} FROM {table} l LEFT JOIN rb_titles t ON t.id = l.title_id \
         WHERE l.tmdb_id = ? {and} ORDER BY l.id"
    ))?;
    let id = || rusqlite::types::Value::Text(tmdb.to_string());
    let whole = [None];
    let wanted: Vec<Option<(u32, u32)>> = match episodes {
        None => whole.to_vec(),
        Some(list) => list.iter().copied().map(Some).collect(),
    };
    let mut found: Vec<Link> = Vec::new();
    let mut read = 0;
    for episode in wanted {
        let mut values = vec![id()];
        if let Some((s, e)) = episode {
            values.extend([i64::from(s).into(), i64::from(e).into()]);
        }
        let mut rows = statement.query(params_from_iter(values))?;
        while let Some(row) = rows.next()? {
            read += 1;
            let cell = |i: usize| -> Value {
                use rusqlite::types::ValueRef;
                match row.get_ref(i) {
                    Ok(ValueRef::Integer(n)) => n.into(),
                    Ok(ValueRef::Real(n)) => n.into(),
                    Ok(ValueRef::Text(t)) => String::from_utf8_lossy(t).into(),
                    _ => Value::Null,
                }
            };
            if let Some(link) = link(&cell, episode, imdb)
                && !found.iter().any(|f| f.id == link.id)
            {
                found.push(link);
            }
        }
    }
    Ok((read, found))
}

pub fn is_reference(id: &str) -> bool {
    (4..=80).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The address of a file on 1fichier, without what follows `#`.
pub fn hoster_link(url: &str) -> Option<String> {
    let url = url.split('#').next()?.trim();
    crate::cached_regex(r"^https://(?:www\.)?1fichier\.com/\?[A-Za-z0-9]+[^\s]*$")
        .is_match(url)
        .then(|| url.to_owned())
}

fn length(secs: i64) -> Option<String> {
    let minutes = (secs + 30) / 60;
    match (secs > 0, minutes / 60, minutes % 60) {
        (false, ..) => None,
        (_, 0, m) => Some(format!("{m} min")),
        (_, h, m) => Some(format!("{h} h {m:02} min")),
    }
}

fn link(
    cell: &dyn Fn(usize) -> Value,
    episode: Option<(u32, u32)>,
    imdb: Option<&str>,
) -> Option<Link> {
    let some = |s: String| Some(s).filter(|s| !s.is_empty());
    let id = text(&cell(0));
    let id = id.strip_prefix("nebula://")?.trim_matches('/').to_owned();
    if !is_reference(&id) {
        return None;
    }
    let media: Value = serde_json::from_str(&text(&cell(10))).unwrap_or_default();
    let tracks = |kind: &str| media[kind].as_array().cloned().unwrap_or_default();
    let names = |kind: &str| {
        let mut out: Vec<String> = Vec::new();
        for track in tracks(kind) {
            let lang: String = text(&track["lang"])
                .to_lowercase()
                .chars()
                .take(3)
                .collect();
            if !lang.is_empty() && lang != "und" && lang != "zxx" && !out.contains(&lang) {
                out.push(lang);
            }
        }
        out
    };
    let (spoken, subtitles) = (names("audio"), names("subtitles"));
    let measured = !spoken.is_empty();
    let mut audio = if measured {
        of_tracks(&tracks("audio"))
    } else {
        Vec::new()
    };
    if audio.is_empty() && !measured {
        audio = declared(&text(&cell(7)));
    }
    let quality = [text(&cell(3)), text(&cell(4)), text(&media["resolution"])]
        .into_iter()
        .find(|q| !q.is_empty())
        .unwrap_or_default();
    let quality = match quality.to_uppercase().as_str() {
        "SD" => "480p".into(),
        "HD" => "720p".into(),
        "FHD" => "1080p".into(),
        "UHD" => "2160p".into(),
        _ => quality,
    };
    let mark = |i: usize, name: &'static str| (number(&cell(i)) == 1).then_some(name);
    let mut quality = parse::quality(&quality);
    for name in [mark(5, "HDR"), mark(6, "REMUX")].into_iter().flatten() {
        if !quality.contains(name) {
            quality = format!("{quality} {name}").trim().to_owned();
        }
    }
    let (lasts, film) = (number(&media["duration_sec"]), number(&cell(15)));
    let title = some(text(&cell(11))).or_else(|| some(text(&cell(12))));
    let year = some(text(&cell(13))).map(|y| format!(" ({y})"));
    let details = [
        title.map(|t| t + &year.unwrap_or_default()),
        length(lasts),
        some(spoken.join(", ")).map(|l| format!("audio {l}")),
        some(subtitles.join(", ")).map(|l| format!("subs {l}")),
        some(text(&cell(8))),
    ];
    let filed = some(text(&cell(14)));
    Some(Link {
        id,
        previous: hoster_link(&text(&cell(9))),
        filename: some(text(&cell(2))),
        quality,
        audio,
        size: u64::try_from(number(&cell(1))).ok().filter(|s| *s > 0),
        details: details
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · "),
        other_title: filed.zip(imdb).is_some_and(|(filed, imdb)| filed != imdb),
        odd_length: episode.is_none()
            && lasts > 0
            && film > 0
            && (lasts - film).abs() > (film / 4).max(15 * 60),
        measured,
        episode,
    })
}

/// The languages who uploaded it wrote down. Nothing written means Spanish:
/// it is a catalog in Spanish.
fn declared(written: &str) -> Vec<&'static str> {
    let mut found = Vec::new();
    let mut other = false;
    for word in written
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|w| !w.is_empty())
    {
        let name = match word {
            "esp" | "spa" | "es" => "esp",
            "cas" | "cast" => "cast",
            "lat" => "lat",
            "eng" | "en" => "eng",
            "aac" | "dts" | "ddp" | "und" | "mp" | "ac" | "ch" => continue,
            w => {
                other |= w.len() == 3;
                continue;
            }
        };
        if !found.contains(&name) {
            found.push(name);
        }
    }
    if found.is_empty() && !other {
        found.push("esp");
    }
    found
}

/// What the tracks of the file say: their name tells Spain's from Latin.
fn of_tracks(tracks: &[Value]) -> Vec<&'static str> {
    let is = |re: &'static str, s: &str| crate::cached_regex(re).is_match(s);
    let mut found = Vec::new();
    for track in tracks {
        let lang = text(&track["lang"]).to_lowercase();
        let title = text(&track["title"]).to_lowercase();
        let unknown = lang.is_empty() || lang == "und";
        let name = if lang.starts_with("es")
            || lang.starts_with("spa")
            || lang.starts_with("lat")
            || lang.starts_with("cas")
            || unknown && is(r"castell|espa[ñn]ol|spanish|latin", &title)
        {
            if lang.starts_with("lat")
                || matches!(lang.as_str(), "es-419" | "es-mx" | "es-ar")
                || is(r"latin|latam|m[eé]xic|neutro", &title)
            {
                "lat"
            } else if lang == "es-es"
                || lang.starts_with("cas")
                || is(r"castell|espa[ñn]a|\bspain\b|\bes-es\b|\bcast\b", &title)
            {
                "cast"
            } else {
                "esp"
            }
        } else if lang.starts_with("en") {
            "eng"
        } else {
            continue;
        };
        if !found.contains(&name) {
            found.push(name);
        }
    }
    if found.contains(&"cast") {
        found.retain(|l| *l != "esp");
    }
    found
}

#[cfg(test)]
mod tests;
