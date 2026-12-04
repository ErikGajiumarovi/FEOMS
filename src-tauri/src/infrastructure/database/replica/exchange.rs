use super::{
    database_error, decode, encode, meta, observe_clock, query_rows, reduce, set_frontier,
    set_meta, DeviceDatabase, RESUME_DRAFT_CLOCK,
};
use crate::application::drive::valid_file_id;
use crate::application::user_sync::{
    self, Change, Contents, Document, Operation, Part, Remote, RemoteItem, MAX_BATCH_EVENTS,
    MAX_DOCUMENT_BYTES, MAX_FILES_PER_TICK, MAX_OBJECT_BYTES, PART_BYTES, VERSION,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use flate2::{bufread::GzDecoder, write::GzEncoder, Compression};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Transaction};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{Read, Write},
    sync::atomic::AtomicBool,
    time::{SystemTime, UNIX_EPOCH},
};

const INVENTORY_INTERVAL: u64 = 6 * 60 * 60;
const SNAPSHOT_INTERVAL: u64 = 7 * 24 * 60 * 60;
const SNAPSHOT_TABLE: &str = "CREATE TABLE operations (writer TEXT NOT NULL, seq INTEGER NOT NULL, bytes BLOB NOT NULL, PRIMARY KEY(writer,seq))";
const SNAPSHOT_ID: i64 = 0x46454f4d;
const MAX_SCAN_PAGES: usize = 100_000;
const INCOMPLETE_BACKUP: &str =
    "Сверка личных данных ещё не завершена. Повторите сохранение после синхронизации.";
const UPGRADE_REQUIRED: &str = "Для чтения личных данных из Google Drive требуется обновить FEOMS.";

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

fn bound(replica: &DeviceDatabase, remote: &dyn Remote) -> Result<String, String> {
    let account = &replica
        .identity()
        .ok_or("Синхронизация личных данных выключена.")?
        .account;
    if account != remote.account() {
        return Err("Для синхронизации подключите Google-аккаунт выбранного профиля.".into());
    }
    Ok(account.clone())
}

pub(super) fn sync(
    replica: &DeviceDatabase,
    remote: &dyn Remote,
    cancel: &AtomicBool,
    force: bool,
) -> Result<(), String> {
    sync_once(replica, remote, cancel, force).map(drop)
}

fn sync_once(
    replica: &DeviceDatabase,
    remote: &dyn Remote,
    cancel: &AtomicBool,
    force: bool,
) -> Result<bool, String> {
    if !force
        && meta(&*replica.lock()?, "retry_at")?
            .and_then(|text| text.parse::<u64>().ok())
            .is_some_and(|at| at > unix_now())
    {
        return Ok(false);
    }
    let result = sync_cycle(replica, remote, cancel, force);
    let db = replica.lock()?;
    match &result {
        Ok(_) => {
            set_meta(&db, "error", None)?;
            set_meta(&db, "failures", None)?;
            set_meta(&db, "retry_at", None)?;
        }
        Err(error) => {
            let attempts = meta(&db, "failures")?
                .and_then(|text| text.parse::<u32>().ok())
                .unwrap_or(0);
            let next_attempt = attempts.saturating_add(1).min(9);
            let jitter = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |time| u64::from(time.subsec_nanos() % 15));
            let retry_at = unix_now() + (1u64 << next_attempt) + jitter;
            set_meta(&db, "error", Some(error))?;
            set_meta(&db, "failures", Some(&next_attempt.to_string()))?;
            set_meta(&db, "retry_at", Some(&retry_at.to_string()))?;
        }
    }
    result
}

fn sync_cycle(
    replica: &DeviceDatabase,
    remote: &dyn Remote,
    cancel: &AtomicBool,
    force: bool,
) -> Result<bool, String> {
    let account = bound(replica, remote)?;
    let complete = pull(replica, remote, cancel, force, &account)?;
    let prepared = revalidate_prepared(replica, remote, cancel)?;
    if let Some(repair) = repair_status(&*replica.lock()?)? {
        return Err(repair);
    }
    let inner_pending = {
        let db = replica.lock()?;
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_inbox) OR
            EXISTS(SELECT 1 FROM sync_ops WHERE applied=0)",
            [],
            |row| row.get::<_, bool>(0),
        )
        .map_err(database_error)?
    };
    if !complete || inner_pending {
        return Ok(false);
    }
    if prepared {
        send_prepared(replica, remote, cancel)?;
    }
    seal_drafts(replica)?;
    for _ in 0..MAX_FILES_PER_TICK {
        let Some(batch) = outgoing(replica, &account)? else {
            break;
        };
        prepare(replica, remote, &account, batch, cancel)?;
        send_prepared(replica, remote, cancel)?;
    }
    let auto_snapshot = {
        let db = replica.lock()?;
        set_meta(&db, "last_sync", Some(&unix_now().to_string()))?;
        !force && snapshot_due(&db)?
    };
    if auto_snapshot {
        set_meta(
            &*replica.lock()?,
            "snapshot_attempt",
            Some(&unix_now().to_string()),
        )?;
        if let Err(error) = save_snapshot(replica, remote, cancel, &account, &[]) {
            set_meta(&*replica.lock()?, "snapshot_error", Some(&error))?;
        }
    }
    Ok(true)
}

fn pull(
    replica: &DeviceDatabase,
    remote: &dyn Remote,
    cancel: &AtomicBool,
    force: bool,
    account: &str,
) -> Result<bool, String> {
    user_sync::cancelled(cancel)?;
    let (cursor, inventory_at) = {
        let db = replica.lock()?;
        (
            meta(&db, "cursor")?,
            meta(&db, "inventory_at")?
                .and_then(|x| x.parse::<u64>().ok())
                .unwrap_or(0),
        )
    };
    let mut cursor = match cursor.as_deref() {
        Some(cursor) if !force && unix_now().saturating_sub(inventory_at) < INVENTORY_INTERVAL => {
            cursor.to_owned()
        }
        _ => inventory(replica, remote, cancel, cursor.as_deref())?,
    };
    let mut complete = false;
    let mut used_cursors = HashSet::new();
    for _ in 0..MAX_FILES_PER_TICK {
        user_sync::cancelled(cancel)?;
        if !used_cursors.insert(cursor.clone()) {
            return Err("Google Drive повторил страницу изменений личных данных.".into());
        }
        let Some(page) = remote.changes(&cursor)? else {
            let db = replica.lock()?;
            set_meta(&db, "cursor", None)?;
            return Err("Список изменений Google Drive обновится при следующей сверке.".into());
        };
        let mut db = replica.lock()?;
        let tx = db.transaction().map_err(database_error)?;
        enqueue(&tx, &page.items)?;
        set_meta(&tx, "cursor", Some(&page.next))?;
        tx.commit().map_err(database_error)?;
        cursor = page.next;
        if page.complete {
            complete = true;
            break;
        }
    }
    receive(replica, remote, account, cancel)?;
    Ok(complete)
}

fn inventory(
    replica: &DeviceDatabase,
    remote: &dyn Remote,
    cancel: &AtomicBool,
    previous_cursor: Option<&str>,
) -> Result<String, String> {
    // Taking the token first keeps changes during a paginated inventory discoverable.
    let start = remote.start_cursor()?;
    let mut ids = HashSet::new();
    let mut items = Vec::new();
    let mut token = None;
    let mut tokens = HashSet::new();
    for _ in 0..MAX_SCAN_PAGES {
        user_sync::cancelled(cancel)?;
        let result = remote.list(token.as_deref())?;
        for item in result.items {
            if ids.insert(item.id.clone()) {
                items.push(item);
            }
        }
        let Some(next) = result.next else {
            let mut db = replica.lock()?;
            let tx = db.transaction().map_err(database_error)?;
            let witnessed = query_rows(
                &tx,
                "SELECT seen.id, replaced.id IS NOT NULL OR damage.id IS NOT NULL
                 FROM sync_seen seen LEFT JOIN sync_replaced replaced ON replaced.id=seen.id
                 LEFT JOIN sync_damage damage ON damage.id=seen.id",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
            )?;
            let known: HashSet<_> = witnessed.iter().map(|(id, _)| id.as_str()).collect();
            if previous_cursor.is_some() {
                items.retain(|item| !known.contains(item.id.as_str()));
            }
            enqueue(&tx, &items)?;
            for (id, _) in witnessed
                .into_iter()
                .filter(|(id, unavailable)| !unavailable && !ids.contains(id))
            {
                // A missing listing entry alone is not evidence of deletion.
                enqueue(
                    &tx,
                    &[RemoteItem {
                        id,
                        removed: true,
                        part: false,
                    }],
                )?;
            }
            // Keep any unread updates to previously witnessed files while refreshing the listing.
            let cursor = previous_cursor.unwrap_or(&start);
            set_meta(&tx, "cursor", Some(cursor))?;
            set_meta(&tx, "inventory_at", Some(&unix_now().to_string()))?;
            tx.commit().map_err(database_error)?;
            return Ok(cursor.to_owned());
        };
        if !tokens.insert(next.clone()) {
            break;
        }
        token = Some(next);
    }
    Err("Google Drive не вернул полный список пакетов личной синхронизации.".into())
}

fn enqueue(db: &Connection, items: &[RemoteItem]) -> Result<(), String> {
    let mut write = db
        .prepare_cached(
            "INSERT INTO sync_inbox (id,removed,part)
         SELECT ?1,?2,?3 WHERE ((?3=0 AND ?2=0)
            OR EXISTS(SELECT 1 FROM sync_seen WHERE id=?1)
            OR EXISTS(SELECT 1 FROM sync_inbox WHERE id=?1))
            AND ?1 NOT IN (SELECT id FROM sync_replaced)
         ON CONFLICT(id) DO UPDATE SET removed=excluded.removed, part=excluded.part",
        )
        .map_err(database_error)?;
    for item in items {
        write
            .execute(params![item.id, item.removed, item.part])
            .map_err(database_error)?;
    }
    Ok(())
}

fn seen(db: &Connection, id: &str) -> Result<Option<String>, String> {
    db.query_row("SELECT digest FROM sync_seen WHERE id=?1", [id], |row| {
        row.get(0)
    })
    .optional()
    .map_err(database_error)
}

fn witness(db: &Connection, id: &str, hash: &str) -> Result<(), String> {
    match seen(db, id)? {
        Some(previous) if previous != hash => {
            Err("Опубликованный пакет личных данных изменился.".into())
        }
        Some(_) => Ok(()),
        None => db
            .execute("INSERT INTO sync_seen VALUES (?1,?2)", params![id, hash])
            .map(|_| ())
            .map_err(database_error),
    }
}

fn repair(replica: &DeviceDatabase, message: &str) -> Result<(), String> {
    set_meta(&*replica.lock()?, "repair", Some(message))?;
    Err(message.into())
}

pub(super) fn repair_status(db: &Connection) -> Result<Option<String>, String> {
    let damaged: bool = db
        .query_row("SELECT EXISTS(SELECT 1 FROM sync_damage)", [], |row| {
            row.get(0)
        })
        .map_err(database_error)?;
    Ok(meta(db, "repair")?.or_else(|| {
        damaged.then(|| "Ранее подтверждённый пакет Google Drive исчез или изменился. Требуется восстановление.".into())
    }))
}

pub(super) fn upgrade_status(db: &Connection) -> Result<Option<String>, String> {
    let required = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_upgrade_required)",
            [],
            |row| row.get::<_, bool>(0),
        )
        .map_err(database_error)?;
    Ok(required.then(|| UPGRADE_REQUIRED.into()))
}

fn remove_from_inbox(db: &Connection, id: &str) -> Result<(), String> {
    db.execute("DELETE FROM sync_inbox WHERE id=?1", [id])
        .map_err(database_error)?;
    db.execute("DELETE FROM sync_deferred WHERE id=?1", [id])
        .map_err(database_error)?;
    Ok(())
}

fn resolve_inbox(db: &Connection, id: &str) -> Result<(), String> {
    remove_from_inbox(db, id)?;
    db.execute("DELETE FROM sync_upgrade_required WHERE id=?1", [id])
        .map_err(database_error)?;
    Ok(())
}

fn defer_inbox(db: &Connection, id: &str, upgrade_required: bool) -> Result<(), String> {
    db.execute("INSERT OR REPLACE INTO sync_deferred VALUES (?1)", [id])
        .map_err(database_error)?;
    if upgrade_required {
        db.execute(
            "INSERT OR IGNORE INTO sync_upgrade_required VALUES (?1)",
            [id],
        )
        .map_err(database_error)?;
    }
    Ok(())
}

fn remember_damage(replica: &DeviceDatabase, id: &str) -> Result<(), String> {
    let mut db = replica.lock()?;
    let tx = db.transaction().map_err(database_error)?;
    mark_damage(&tx, id)?;
    tx.commit().map_err(database_error)
}

fn mark_damage(db: &Connection, id: &str) -> Result<(), String> {
    db.execute("INSERT OR IGNORE INTO sync_damage VALUES (?1)", [id])
        .map_err(database_error)?;
    remove_from_inbox(db, id)
}

fn accept_replacements(db: &Connection, ids: &[String]) -> Result<(), String> {
    for id in ids {
        db.execute("INSERT OR IGNORE INTO sync_replaced VALUES (?1)", [id])
            .map_err(database_error)?;
        db.execute("DELETE FROM sync_damage WHERE id=?1", [id])
            .map_err(database_error)?;
        resolve_inbox(db, id)?;
    }
    Ok(())
}

fn receive(
    replica: &DeviceDatabase,
    remote: &dyn Remote,
    account: &str,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let queue = query_rows(
        &*replica.lock()?,
        "SELECT inbox.id,removed,part FROM sync_inbox inbox
        LEFT JOIN sync_deferred deferred ON inbox.id=deferred.id
        ORDER BY deferred.id IS NOT NULL,deferred.rowid,removed DESC,inbox.id LIMIT ?1",
        [MAX_FILES_PER_TICK as u64],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, bool>(1)?,
                row.get::<_, bool>(2)?,
            ))
        },
    )?;
    let mut replaced: HashSet<String> = query_rows(
        &*replica.lock()?,
        "SELECT id FROM sync_replaced",
        [],
        |row| row.get(0),
    )?
    .into_iter()
    .collect();
    for (id, removed, part) in queue {
        user_sync::cancelled(cancel)?;
        if replaced.contains(&id) {
            resolve_inbox(&*replica.lock()?, &id)?;
            continue;
        }
        let known = seen(&*replica.lock()?, &id)?;
        let Some(bytes) = remote.read(&id)? else {
            if known.is_some() {
                remote.start_cursor()?;
                remember_damage(replica, &id)?;
            } else if removed {
                remove_from_inbox(&*replica.lock()?, &id)?;
            } else {
                defer_inbox(&*replica.lock()?, &id, false)?;
            }
            continue;
        };
        let hash = user_sync::digest(&bytes);
        if let Some(previous) = known {
            if hash != previous {
                remember_damage(replica, &id)?;
            } else {
                resolve_inbox(&*replica.lock()?, &id)?;
            }
            continue;
        }
        if part {
            continue;
        }
        let incoming = match read_document(remote, account, &bytes, cancel, &replaced)? {
            Package::Ready(incoming) => incoming,
            state => {
                defer_inbox(
                    &*replica.lock()?,
                    &id,
                    matches!(state, Package::UpgradeRequired),
                )?;
                continue;
            }
        };
        let result = ingest_object(replica, &id, &hash, &incoming);
        if let Err(error) = result {
            return repair(replica, &error);
        }
        replaced.extend(incoming.replaces);
        if let Some(warning) = incoming.warning {
            set_meta(&*replica.lock()?, "snapshot_error", Some(warning))?;
        }
    }
    Ok(())
}

struct Incoming {
    operations: Vec<Operation>,
    parts: Vec<Part>,
    replaces: Vec<String>,
    warning: Option<&'static str>,
}

enum Package {
    Ready(Incoming),
    Deferred,
    UpgradeRequired,
}

fn read_document(
    remote: &dyn Remote,
    account: &str,
    bytes: &[u8],
    cancel: &AtomicBool,
    replaced: &HashSet<String>,
) -> Result<Package, String> {
    let mut doc = match decode_document(bytes, account) {
        Ok(Some(doc)) => doc,
        Ok(None) => return Ok(Package::UpgradeRequired),
        Err(_) => return Ok(Package::Deferred),
    };
    let mut witnesses = Vec::new();
    if let Contents::Manifest {
        sha256,
        size,
        parts,
    } = doc.contents
    {
        if size > MAX_DOCUMENT_BYTES
            || size == 0
            || !user_sync::is_hash(&sha256)
            || parts.len() != size.div_ceil(PART_BYTES)
        {
            return Ok(Package::Deferred);
        }
        if parts.iter().any(|part| replaced.contains(&part.id)) {
            return Ok(Package::Ready(Incoming {
                operations: Vec::new(),
                parts: Vec::new(),
                replaces: Vec::new(),
                warning: None,
            }));
        }
        let mut whole = Vec::with_capacity(size);
        let mut seen = HashSet::new();
        for part in &parts {
            user_sync::cancelled(cancel)?;
            if !valid_file_id(&part.id)
                || !seen.insert(&part.id)
                || !user_sync::is_hash(&part.sha256)
            {
                return Ok(Package::Deferred);
            }
            let Some(chunk) = remote.read(&part.id)? else {
                return Ok(Package::Deferred);
            };
            if chunk.len() != (size - whole.len()).min(PART_BYTES)
                || user_sync::digest(&chunk) != part.sha256
            {
                return Ok(Package::Deferred);
            }
            whole.extend_from_slice(&chunk);
        }
        if user_sync::digest(&whole) != sha256 {
            return Ok(Package::Deferred);
        }
        doc = match decode_document(&whole, account) {
            Ok(Some(assembled)) => assembled,
            Ok(None) => return Ok(Package::UpgradeRequired),
            Err(_) => return Ok(Package::Deferred),
        };
        witnesses = parts;
    }
    let mut warning = None;
    let mut replaces = Vec::new();
    let mut ops = match doc.contents {
        Contents::Operations { operations } => {
            if operations.is_empty()
                || operations.len() > MAX_BATCH_EVENTS
                || !operations.windows(2).all(|pair| {
                    pair[0].writer == pair[1].writer
                        && pair[0].seq.checked_add(1) == Some(pair[1].seq)
                })
            {
                return Ok(Package::Deferred);
            }
            operations
        }
        Contents::Snapshot { sqlite } => match snapshot_ops(&sqlite) {
            Ok(ops) => ops,
            Err(_) => {
                warning =
                    Some("Один из снимков SQLite повреждён. FEOMS использует журнал операций.");
                Vec::new()
            }
        },
        Contents::Recovery {
            sqlite,
            replaces: ids,
        } => {
            if ids.is_empty()
                || !ids.windows(2).all(|pair| pair[0] < pair[1])
                || ids.iter().any(|id| !valid_file_id(id))
            {
                return Ok(Package::Deferred);
            }
            replaces = ids;
            let Ok(ops) = snapshot_ops(&sqlite) else {
                return Ok(Package::Deferred);
            };
            ops
        }
        Contents::Manifest { .. } => return Ok(Package::Deferred),
    };
    if ops.iter().any(|op| {
        op.writer.is_nil()
            || op.seq == 0
            || op.seq > i64::MAX as u64
            || op.clock == 0
            || op.clock > i64::MAX as u64
            || reduce::validate(account, &op.change).is_err()
    }) {
        return Ok(Package::Deferred);
    }
    for op in &mut ops {
        op.retire_bookmark().map_err(database_error)?;
    }
    Ok(Package::Ready(Incoming {
        operations: ops,
        parts: witnesses,
        replaces,
        warning,
    }))
}

fn decode_document(bytes: &[u8], account: &str) -> Result<Option<Document>, String> {
    #[derive(serde::Deserialize)]
    struct Header {
        version: u32,
        account: String,
    }
    let mut decoded = Vec::new();
    let bytes = if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut decoder = GzDecoder::new(bytes);
        (&mut decoder)
            .take(MAX_DOCUMENT_BYTES as u64 + 1)
            .read_to_end(&mut decoded)
            .map_err(database_error)?;
        if decoded.len() > MAX_DOCUMENT_BYTES || !decoder.into_inner().is_empty() {
            return Err("Некорректный размер сжатого пакета личных данных.".into());
        }
        decoded.as_slice()
    } else {
        bytes
    };
    let header: Header = decode(bytes)?;
    if header.account != account {
        return Err("Данные синхронизации принадлежат другому профилю.".into());
    }
    if !matches!(header.version, 1 | VERSION) {
        return Ok(None);
    }
    decode(bytes).map(Some)
}

fn ingest_object(
    replica: &DeviceDatabase,
    id: &str,
    hash: &str,
    incoming: &Incoming,
) -> Result<(), String> {
    let mut db = replica.lock()?;
    let tx = db.transaction().map_err(database_error)?;
    let mut writers = HashSet::new();
    for op in &incoming.operations {
        let writer = op.writer.to_string();
        let bytes = encode(op)?;
        let previous: Option<Vec<u8>> = tx
            .query_row(
                "SELECT bytes FROM sync_ops WHERE writer=?1 AND seq=?2",
                params![writer, op.seq],
                |row| row.get(0),
            )
            .optional()
            .map_err(database_error)?;
        if previous.as_ref().is_some_and(|previous| previous != &bytes) {
            return Err(
                "Один идентификатор операции содержит разные данные. Требуется восстановление."
                    .into(),
            );
        }
        tx.execute(
            "INSERT INTO sync_ops VALUES (?1,?2,?3,?4,0,1)
            ON CONFLICT(writer,seq) DO UPDATE SET verified=1",
            params![writer, op.seq, op.clock, bytes],
        )
        .map_err(database_error)?;
        writers.insert(writer);
    }
    let installation = &replica
        .identity()
        .ok_or("Личный профиль синхронизации не выбран.")?
        .installation;
    for writer in writers {
        replay_contiguous(&tx, &writer, installation)?;
    }
    for part in &incoming.parts {
        witness(&tx, &part.id, &part.sha256)?;
    }
    witness(&tx, id, hash)?;
    accept_replacements(&tx, &incoming.replaces)?;
    resolve_inbox(&tx, id)?;
    tx.commit().map_err(database_error)
}

fn replay_contiguous(tx: &Transaction<'_>, writer: &str, installation: &str) -> Result<(), String> {
    let mut frontier = tx
        .query_row(
            "SELECT seq FROM sync_frontier WHERE writer=?1",
            [writer],
            |row| row.get::<_, u64>(0),
        )
        .optional()
        .map_err(database_error)?
        .unwrap_or(0);
    let staged = query_rows(
        tx,
        "SELECT seq,bytes FROM sync_ops WHERE writer=?1 AND seq>?2 ORDER BY seq",
        params![writer, frontier],
        |row| Ok((row.get::<_, u64>(0)?, row.get::<_, Vec<u8>>(1)?)),
    )?;
    for (seq, bytes) in staged {
        if frontier.checked_add(1) != Some(seq) {
            break;
        }
        let op: Operation = decode(&bytes)?;
        observe_clock(tx, op.clock)?;
        reduce::apply(tx, &op, installation)?;
        tx.execute(
            "UPDATE sync_ops SET applied=1 WHERE writer=?1 AND seq=?2",
            params![writer, seq],
        )
        .map_err(database_error)?;
        frontier = seq;
    }
    set_frontier(tx, writer, frontier)
}

fn seal_drafts(replica: &DeviceDatabase) -> Result<(), String> {
    let installation = &replica
        .identity()
        .ok_or("Личный профиль синхронизации не выбран.")?
        .installation;
    let mut db = replica.lock()?;
    let tx = db.transaction().map_err(database_error)?;
    let pending = query_rows(
        &tx,
        "SELECT id,bytes FROM sync_drafts ORDER BY id",
        [],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)),
    )?;
    for (id, bytes) in pending {
        let change: Change = decode(&bytes)?;
        match &change {
            Change::Resume {
                installation: origin,
                ..
            } if origin == installation => {
                let captured =
                    meta(&tx, RESUME_DRAFT_CLOCK)?.and_then(|value| value.parse::<u64>().ok());
                let newer: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sync_rank WHERE kind='resume' AND id=?1
                    AND (?2 IS NULL OR substr(rank,3,20)>=?2))",
                        params![origin, captured.map(|clock| format!("{clock:020}"))],
                        |row| row.get(0),
                    )
                    .map_err(database_error)?;
                if newer {
                    reduce::use_resume_checkpoint(&tx, origin)?;
                } else {
                    replica.record(&tx, change, false)?;
                }
                set_meta(&tx, RESUME_DRAFT_CLOCK, None)?;
            }
            Change::Resume { .. } => {}
            Change::Listen { .. } if reduce::is_deleted(&tx, "listen", &id)? => {}
            _ => replica.record(&tx, change, false)?,
        }
        tx.execute("DELETE FROM sync_drafts WHERE id=?1", [id])
            .map_err(database_error)?;
    }
    tx.commit().map_err(database_error)
}

struct Outgoing {
    range: Option<(String, u64, u64)>,
    body: Vec<u8>,
}

fn outgoing(replica: &DeviceDatabase, account: &str) -> Result<Option<Outgoing>, String> {
    let db = replica.lock()?;
    let first: Option<(String, u64)> = db.query_row(
        "SELECT writer,seq FROM sync_ops WHERE verified=0 AND applied=1 ORDER BY writer,seq LIMIT 1",
        [], |row| Ok((row.get(0)?,row.get(1)?))).optional().map_err(database_error)?;
    let Some((writer, first)) = first else {
        return Ok(None);
    };
    let rows = query_rows(
        &db,
        "SELECT seq,bytes FROM sync_ops WHERE writer=?1 AND seq>=?2 AND applied=1
        AND verified=0 ORDER BY seq LIMIT ?3",
        params![writer, first, MAX_BATCH_EVENTS as u64],
        |row| Ok((row.get::<_, u64>(0)?, row.get::<_, Vec<u8>>(1)?)),
    )?;
    let mut ops = Vec::new();
    let mut size = 256;
    for (seq, bytes) in rows {
        if Some(seq) != first.checked_add(ops.len() as u64)
            || (!ops.is_empty() && size + bytes.len() > PART_BYTES)
        {
            break;
        }
        size += bytes.len() + 1;
        ops.push(decode(&bytes)?);
    }
    let last = first + (ops.len() as u64) - 1;
    let body = encode(&Document {
        account: account.into(),
        version: VERSION,
        contents: Contents::Operations { operations: ops },
    })?;
    Ok(Some(Outgoing {
        range: Some((writer, first, last)),
        body,
    }))
}

fn prepare(
    replica: &DeviceDatabase,
    remote: &dyn Remote,
    account: &str,
    batch: Outgoing,
    cancel: &AtomicBool,
) -> Result<(), String> {
    user_sync::cancelled(cancel)?;
    if batch.body.len() > MAX_DOCUMENT_BYTES {
        return Err("Пакет личных данных превышает допустимый размер.".into());
    }
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&batch.body).map_err(database_error)?;
    let compressed = encoder.finish().map_err(database_error)?;
    let body = if compressed.len() < batch.body.len() {
        compressed
    } else {
        batch.body
    };
    let id = remote.new_id()?;
    let mut parts = Vec::new();
    let mut document = body.clone();
    if body.len() > MAX_OBJECT_BYTES {
        for bytes in body.chunks(PART_BYTES) {
            user_sync::cancelled(cancel)?;
            parts.push(Part {
                id: remote.new_id()?,
                sha256: user_sync::digest(bytes),
            });
        }
        document = encode(&Document {
            version: VERSION,
            account: account.into(),
            contents: Contents::Manifest {
                size: body.len(),
                sha256: user_sync::digest(&body),
                parts: parts.clone(),
            },
        })?;
    }
    let mut db = replica.lock()?;
    let tx = db.transaction().map_err(database_error)?;
    let range = batch.range.as_ref();
    tx.execute(
        "INSERT INTO sync_upload VALUES (1,?1,?2,?3,?4,?5,?6)",
        params![
            id,
            range.map(|range| &range.0),
            range.map(|range| range.1),
            range.map(|range| range.2),
            body,
            document
        ],
    )
    .map_err(database_error)?;
    for (index, part) in parts.iter().enumerate() {
        let offset = index * PART_BYTES;
        let len = PART_BYTES.min(body.len() - offset);
        tx.execute(
            "INSERT INTO sync_upload_parts (position,id,start,length) VALUES (?1,?2,?3,?4)",
            params![index, part.id, offset, len],
        )
        .map_err(database_error)?;
    }
    tx.commit().map_err(database_error)
}

fn confirm(
    replica: &DeviceDatabase,
    remote: &dyn Remote,
    id: &str,
    bytes: &[u8],
    part: bool,
) -> Result<(), String> {
    let matches = |remote_bytes: &[u8]| user_sync::digest(remote_bytes) == user_sync::digest(bytes);
    if let Some(existing) = remote.read(id)? {
        if matches(&existing) {
            return Ok(());
        }
        return repair(
            replica,
            "Google Drive вернул другие данные для сохранённого ID. Требуется восстановление.",
        );
    }
    let write = remote.create(id, bytes, part);
    match remote.read(id)? {
        Some(existing) if matches(&existing) => Ok(()),
        Some(_) => repair(
            replica,
            "Подтверждённый файл Google Drive не прошёл проверку.",
        ),
        None => Err(write
            .err()
            .unwrap_or_else(|| "Google Drive ещё не подтвердил запись.".into())),
    }
}

struct PreparedUpload {
    id: String,
    writer: Option<String>,
    first: Option<u64>,
    last: Option<u64>,
    body: Vec<u8>,
    document: Vec<u8>,
    parts: Vec<PreparedPart>,
}

struct PreparedPart {
    id: String,
    start: usize,
    length: usize,
    verified: bool,
}

impl PreparedPart {
    fn bytes<'a>(&self, body: &'a [u8]) -> Result<&'a [u8], String> {
        self.start
            .checked_add(self.length)
            .and_then(|end| body.get(self.start..end))
            .ok_or_else(|| "Повреждена исходящая очередь.".into())
    }
}

fn prepared_upload(db: &Connection) -> Result<Option<PreparedUpload>, String> {
    let Some(mut upload) = db
        .query_row(
            "SELECT id,writer,first,last,bytes,document FROM sync_upload",
            [],
            |row| {
                Ok(PreparedUpload {
                    id: row.get(0)?,
                    writer: row.get(1)?,
                    first: row.get(2)?,
                    last: row.get(3)?,
                    body: row.get(4)?,
                    document: row.get(5)?,
                    parts: Vec::new(),
                })
            },
        )
        .optional()
        .map_err(database_error)?
    else {
        return Ok(None);
    };
    upload.parts = query_rows(
        db,
        "SELECT id,start,length,verified FROM sync_upload_parts ORDER BY position",
        [],
        |row| {
            Ok(PreparedPart {
                id: row.get(0)?,
                start: row.get(1)?,
                length: row.get(2)?,
                verified: row.get(3)?,
            })
        },
    )?;
    Ok(Some(upload))
}

fn clear_prepared(db: &Connection) -> Result<(), String> {
    db.execute("DELETE FROM sync_upload_parts", [])
        .map_err(database_error)?;
    db.execute("DELETE FROM sync_upload", [])
        .map_err(database_error)?;
    Ok(())
}

fn revalidate_prepared(
    replica: &DeviceDatabase,
    remote: &dyn Remote,
    cancel: &AtomicBool,
) -> Result<bool, String> {
    let upload = {
        let db = replica.lock()?;
        prepared_upload(&db)?
    };
    let Some(upload) = upload else {
        return Ok(false);
    };
    let superseded: bool = replica
        .lock()?
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_replaced WHERE id=?1
         OR id IN (SELECT id FROM sync_upload_parts))",
            [&upload.id],
            |row| row.get(0),
        )
        .map_err(database_error)?;
    let mut damaged = Vec::new();
    if !superseded {
        user_sync::cancelled(cancel)?;
        let parent = remote.read(&upload.id)?;
        if parent
            .as_deref()
            .is_some_and(|remote| remote != upload.document.as_slice())
        {
            damaged.push(upload.id.as_str());
        }
        for part in &upload.parts {
            if part.verified || parent.is_some() {
                user_sync::cancelled(cancel)?;
                let expected = part.bytes(&upload.body)?;
                if remote.read(&part.id)?.as_deref() != Some(expected) {
                    damaged.push(part.id.as_str());
                }
            }
        }
        if damaged.is_empty() {
            return Ok(true);
        }
        if !damaged.contains(&upload.id.as_str()) {
            damaged.push(&upload.id);
        }
        remote.start_cursor()?;
    }
    let mut db = replica.lock()?;
    let tx = db.transaction().map_err(database_error)?;
    for id in damaged {
        mark_damage(&tx, id)?;
    }
    clear_prepared(&tx)?;
    tx.commit().map_err(database_error)?;
    Ok(false)
}

fn send_prepared(
    replica: &DeviceDatabase,
    remote: &dyn Remote,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let upload = prepared_upload(&*replica.lock()?)?
        .ok_or("Исходящий пакет для подтверждения не найден.")?;
    for part in &upload.parts {
        if !part.verified {
            user_sync::cancelled(cancel)?;
            confirm(replica, remote, &part.id, part.bytes(&upload.body)?, true)?;
            replica
                .lock()?
                .execute(
                    "UPDATE sync_upload_parts SET verified=1 WHERE id=?1",
                    [&part.id],
                )
                .map_err(database_error)?;
        }
    }
    user_sync::cancelled(cancel)?;
    confirm(replica, remote, &upload.id, &upload.document, false)?;
    let mut db = replica.lock()?;
    let tx = db.transaction().map_err(database_error)?;
    witness(&tx, &upload.id, &user_sync::digest(&upload.document))?;
    for part in &upload.parts {
        witness(&tx, &part.id, &user_sync::digest(part.bytes(&upload.body)?))?;
    }
    if let (Some(writer), Some(first), Some(last)) = (upload.writer, upload.first, upload.last) {
        tx.execute(
            "UPDATE sync_ops SET verified=1 WHERE writer=?1 AND seq BETWEEN ?2 AND ?3",
            params![writer, first, last],
        )
        .map_err(database_error)?;
    } else {
        if let Contents::Recovery { replaces, .. } =
            decode_document(&upload.body, remote.account())?
                .ok_or(UPGRADE_REQUIRED)?
                .contents
        {
            accept_replacements(&tx, &replaces)?;
        }
        set_meta(&tx, "last_snapshot", Some(&unix_now().to_string()))?;
        set_meta(&tx, "snapshot_error", None)?;
    }
    clear_prepared(&tx)?;
    tx.commit().map_err(database_error)
}

pub(super) fn snapshot(
    replica: &DeviceDatabase,
    remote: &dyn Remote,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let account = bound(replica, remote)?;
    if !sync_once(replica, remote, cancel, true)? {
        return Err(INCOMPLETE_BACKUP.into());
    }
    save_snapshot(replica, remote, cancel, &account, &[])
}

fn snapshot_due(db: &Connection) -> Result<bool, String> {
    let previous = [meta(db, "last_snapshot")?, meta(db, "snapshot_attempt")?]
        .into_iter()
        .flatten()
        .filter_map(|value| value.parse().ok())
        .max()
        .unwrap_or(0);
    if unix_now().saturating_sub(previous) < SNAPSHOT_INTERVAL {
        return Ok(false);
    }
    db.query_row(
        "SELECT COUNT(*) >= 256 FROM sync_ops WHERE applied=1 AND verified=1",
        [],
        |row| row.get(0),
    )
    .map_err(database_error)
}

fn save_snapshot(
    replica: &DeviceDatabase,
    remote: &dyn Remote,
    cancel: &AtomicBool,
    account: &str,
    replaces: &[String],
) -> Result<(), String> {
    let file = tempfile::NamedTempFile::new_in(replica.profile_dir()).map_err(database_error)?;
    {
        let mut snapshot = Connection::open(file.path()).map_err(database_error)?;
        snapshot
            .pragma_update(None, "application_id", SNAPSHOT_ID)
            .map_err(database_error)?;
        snapshot
            .execute_batch(SNAPSHOT_TABLE)
            .map_err(database_error)?;
        let db = replica.lock()?;
        let recovery = !replaces.is_empty();
        let incomplete: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sync_ops WHERE applied=0 OR (NOT ?1 AND verified=0))
             OR EXISTS(SELECT 1 FROM sync_drafts)
             OR EXISTS(SELECT 1 FROM sync_upload)",
                [recovery],
                |row| row.get(0),
            )
            .map_err(database_error)?;
        if incomplete {
            return Err(INCOMPLETE_BACKUP.into());
        }
        let mut read = db.prepare("SELECT writer,seq,bytes FROM sync_ops WHERE applied=1 AND (verified=1 OR ?1) ORDER BY writer,seq")
            .map_err(database_error)?;
        let mut rows = read.query([recovery]).map_err(database_error)?;
        let tx = snapshot.transaction().map_err(database_error)?;
        {
            let mut write = tx
                .prepare("INSERT INTO operations VALUES (?1,?2,?3)")
                .map_err(database_error)?;
            let mut prefix = BTreeMap::<String, u64>::new();
            while let Some(row) = rows.next().map_err(database_error)? {
                user_sync::cancelled(cancel)?;
                let writer: String = row.get(0).map_err(database_error)?;
                let seq: u64 = row.get(1).map_err(database_error)?;
                let frontier = prefix.entry(writer.clone()).or_default();
                if frontier.checked_add(1) != Some(seq) {
                    return Err(INCOMPLETE_BACKUP.into());
                }
                write
                    .execute(params![
                        writer,
                        seq,
                        row.get::<_, Vec<u8>>(2).map_err(database_error)?
                    ])
                    .map_err(database_error)?;
                *frontier = seq;
            }
        }
        tx.commit().map_err(database_error)?;
    }
    let raw_size = file.as_file().metadata().map_err(database_error)?.len();
    if raw_size > ((MAX_DOCUMENT_BYTES - 1024) / 4 * 3) as u64 {
        return Err("Журнал превышает размер одного снимка. Отдельные пакеты остаются доступны для восстановления.".into());
    }
    let sqlite = STANDARD.encode(fs::read(file.path()).map_err(database_error)?);
    let contents = if replaces.is_empty() {
        Contents::Snapshot { sqlite }
    } else {
        Contents::Recovery {
            sqlite,
            replaces: replaces.to_vec(),
        }
    };
    let body = encode(&Document {
        version: VERSION,
        account: account.to_owned(),
        contents,
    })?;
    prepare(
        replica,
        remote,
        account,
        Outgoing { range: None, body },
        cancel,
    )?;
    send_prepared(replica, remote, cancel)
}

fn snapshot_ops(encoded: &str) -> Result<Vec<Operation>, String> {
    let bytes = STANDARD.decode(encoded).map_err(database_error)?;
    let mut file = tempfile::NamedTempFile::new().map_err(database_error)?;
    file.write_all(&bytes).map_err(database_error)?;
    let db = Connection::open_with_flags(file.path(), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(database_error)?;
    db.pragma_update(None, "trusted_schema", false)
        .map_err(database_error)?;
    let app: i64 = db
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(database_error)?;
    let schema: String = db
        .query_row(
            "SELECT sql FROM sqlite_schema WHERE name='operations' AND type='table'",
            [],
            |row| row.get(0),
        )
        .map_err(database_error)?;
    let integrity: String = db
        .query_row("PRAGMA quick_check", [], |row| row.get(0))
        .map_err(database_error)?;
    if app != SNAPSHOT_ID || schema != SNAPSHOT_TABLE || integrity != "ok" {
        return Err("Снимок SQLite личных данных повреждён.".into());
    }
    let rows = query_rows(
        &db,
        "SELECT writer,seq,bytes FROM operations ORDER BY writer,seq",
        [],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, u64>(1)?,
                row.get::<_, Vec<u8>>(2)?,
            ))
        },
    )?;
    let mut prefixes = BTreeMap::<String, u64>::new();
    rows.into_iter()
        .map(|(writer, seq, bytes)| {
            let op: Operation = decode(&bytes)?;
            let prefix = prefixes.entry(writer.clone()).or_default();
            if prefix.checked_add(1) != Some(seq)
                || op.writer.to_string() != writer
                || op.seq != seq
            {
                return Err("Снимок SQLite содержит разрыв в журнале.".into());
            }
            *prefix = seq;
            Ok(op)
        })
        .collect()
}

pub(super) fn recover(
    replica: &DeviceDatabase,
    remote: &dyn Remote,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let account = bound(replica, remote)?;
    user_sync::cancelled(cancel)?;
    if repair_status(&*replica.lock()?)?.is_none() {
        return Err("Для личной синхронизации восстановление сейчас не требуется.".into());
    }
    if !pull(replica, remote, cancel, true, &account)? {
        return Err(INCOMPLETE_BACKUP.into());
    }
    let prepared = revalidate_prepared(replica, remote, cancel)?;
    {
        let db = replica.lock()?;
        if let Some(error) = meta(&db, "repair")? {
            return Err(error);
        }
        let unread: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_inbox i WHERE i.id NOT IN (SELECT id FROM sync_deferred))",
            [], |row| row.get(0),
        ).map_err(database_error)?;
        if unread {
            return Err(INCOMPLETE_BACKUP.into());
        }
    }
    if prepared {
        send_prepared(replica, remote, cancel)?;
    }
    if repair_status(&*replica.lock()?)?.is_none() {
        return Ok(());
    }
    let replaced = query_rows(
        &*replica.lock()?,
        "SELECT id FROM sync_damage UNION SELECT id FROM sync_replaced ORDER BY id",
        [],
        |row| row.get::<_, String>(0),
    )?;
    seal_drafts(replica)?;
    save_snapshot(replica, remote, cancel, &account, &replaced)
}
