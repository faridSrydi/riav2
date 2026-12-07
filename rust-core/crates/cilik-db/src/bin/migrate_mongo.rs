use anyhow::{Context, Result};
use bson::{doc, Document};
use futures::stream::{self, StreamExt, TryStreamExt};
use mongodb::options::ClientOptions;
use mongodb::Client as MongoClient;
use std::time::Duration;

const SOURCES: &[(&str, &str)] = &[
    ("MONGO_BOT_SRC", "bot"),
    ("MONGO_CLIENT_SRC", "client"),
    ("MONGO_EXPIRED_SRC", "expired"),
    ("MONGO_UTILS_SRC", "utils"),
    ("MONGO_TOPCMD_SRC", "topcmdbot"),
];

async fn connect_client(uri: &str, label: &str) -> Result<MongoClient> {
    let mut opts = ClientOptions::parse(uri)
        .await
        .with_context(|| format!("Failed to parse URI for {label}"))?;
    opts.connect_timeout = Some(Duration::from_secs(15));
    opts.server_selection_timeout = Some(Duration::from_secs(15));
    opts.max_pool_size = Some(20);
    opts.app_name = Some("ria-v2-migrator".to_string());
    let client = MongoClient::with_options(opts)?;
    client
        .database("admin")
        .run_command(doc! { "ping": 1 })
        .await
        .with_context(|| format!("Failed to ping MongoDB cluster for {label}"))?;
    Ok(client)
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let inspect_clients = args.iter().any(|a| a == "--inspect-clients");
    let inspect_filters_wlcm = args.iter().any(|a| a == "--inspect-filters-wlcm");
    let clean_filter_641527902 = args.iter().any(|a| a == "--clean-filter-641527902");
    let clean_stale_prem = args.iter().any(|a| a == "--clean-stale-prem");
    let execute = args.iter().any(|a| a == "--execute");
    let only_dbs: Vec<String> = args
        .iter()
        .skip(1)
        .filter(|a| !a.starts_with("--"))
        .cloned()
        .collect();

    let target_uri = std::env::var("MONGO_TARGET_URI")
        .context("Missing env var MONGO_TARGET_URI")?;
    let dst_client = connect_client(&target_uri, "TARGET").await?;

    if inspect_clients {
        return run_inspect_clients(&dst_client).await;
    }
    if inspect_filters_wlcm {
        return run_inspect_filters_wlcm(&dst_client).await;
    }
    if clean_filter_641527902 {
        return run_clean_filter_641527902(&dst_client).await;
    }
    if clean_stale_prem {
        return run_clean_stale_prem(&dst_client).await;
    }
    println!(
        "[OK] Connected to TARGET cluster (mode: {})",
        if execute { "EXECUTE (non-destructive upsert)" } else { "DRY-RUN (read-only audit)" }
    );

    // Audit existing `ubot` database on target cluster (never modified!)
    let ubot_db = dst_client.database("ubot");
    let ubot_colls: Vec<String> = ubot_db
        .list_collection_names()
        .await?
        .into_iter()
        .filter(|c| !c.starts_with("system."))
        .collect();
    let mut ubot_docs = 0u64;
    for c in &ubot_colls {
        ubot_docs += ubot_db.collection::<Document>(c).count_documents(doc! {}).await?;
    }
    println!(
        "[INFO] Target existing `ubot` DB: {} collections, {} docs (UNTOUCHED)",
        ubot_colls.len(),
        ubot_docs
    );

    let mut grand_src = 0u64;
    let mut grand_copied = 0u64;
    let mut grand_dst_after = 0u64;

    for &(env_key, db_name) in SOURCES {
        if !only_dbs.is_empty() && !only_dbs.iter().any(|d| d == db_name) {
            continue;
        }
        let src_uri = std::env::var(env_key)
            .with_context(|| format!("Missing env var {env_key}"))?;
        let src_client = connect_client(&src_uri, env_key).await?;

        let src_db = src_client.database(db_name);
        let dst_db = dst_client.database(db_name);
        let mut colls: Vec<String> = src_db
            .list_collection_names()
            .await?
            .into_iter()
            .filter(|c| !c.starts_with("system."))
            .collect();
        colls.sort();

        println!("\n=== Database: {db_name} ({} collections) ===", colls.len());
        for cname in colls {
            let src_coll = src_db.collection::<Document>(&cname);
            let dst_coll = dst_db.collection::<Document>(&cname);
            let src_count = src_coll.count_documents(doc! {}).await?;
            let dst_before = dst_coll.count_documents(doc! {}).await?;
            grand_src += src_count;

            if !execute {
                println!(
                    "  [DRY-RUN] {db_name}.{cname:<28} src={src_count:<6} dst_now={dst_before}"
                );
                grand_dst_after += dst_before;
                continue;
            }

            let docs: Vec<Document> = src_coll.find(doc! {}).await?.try_collect().await?;
            let mut copied = 0u64;
            let mut failed = 0u64;

            let mut futs = stream::iter(docs.into_iter().map(|d| {
                let dst = dst_coll.clone();
                async move {
                    let Some(id_val) = d.get("_id").cloned() else {
                        return Ok::<bool, mongodb::error::Error>(false);
                    };
                    dst.replace_one(doc! { "_id": id_val }, d)
                        .upsert(true)
                        .await?;
                    Ok(true)
                }
            }))
            .buffer_unordered(16);

            while let Some(res) = futs.next().await {
                match res {
                    Ok(true) => copied += 1,
                    Ok(false) => {}
                    Err(err) => {
                        failed += 1;
                        eprintln!("    [WARN] upsert error on {db_name}.{cname}: {err}");
                    }
                }
            }

            let dst_after = dst_coll.count_documents(doc! {}).await?;
            grand_copied += copied;
            grand_dst_after += dst_after;
            println!(
                "  [COPIED ] {db_name}.{cname:<28} src={src_count:<6} dst_before={dst_before:<6} dst_after={dst_after:<6} upserted={copied} failed={failed}"
            );
        }
    }

    println!("\n============================================================");
    if execute {
        println!(
            "DONE: upserted={grand_copied}, total_src={grand_src}, total_dst_after={grand_dst_after}"
        );
        println!("Source clusters were NOT modified or deleted (safe rollback preserved).");
    } else {
        println!(
            "DRY-RUN COMPLETE: total_src={grand_src}, total_dst_now={grand_dst_after}"
        );
    }

    Ok(())
}

fn get_i64(doc: &Document, key: &str) -> Option<i64> {
    match doc.get(key) {
        Some(bson::Bson::Int64(v)) => Some(*v),
        Some(bson::Bson::Int32(v)) => Some(*v as i64),
        Some(bson::Bson::Double(v)) => Some(*v as i64),
        _ => None,
    }
}

async fn run_inspect_clients(client: &MongoClient) -> Result<()> {
    use chrono::{DateTime, Utc};
    use std::collections::{HashMap, HashSet};

    // Get authoritative UTC time from MongoDB Atlas server itself
    let hello = client.database("admin").run_command(doc! { "hello": 1 }).await?;
    let server_now: DateTime<Utc> = hello
        .get_datetime("localTime")
        .map(|dt| dt.to_chrono())
        .unwrap_or_else(|_| Utc::now());
    println!("[INFO] MongoDB Atlas UTC time: {}", server_now.format("%Y-%m-%d %H:%M:%S UTC"));

    // Load client.ubotdb
    let ubot_docs: Vec<Document> = client
        .database("client")
        .collection::<Document>("ubotdb")
        .find(doc! {})
        .await?
        .try_collect()
        .await?;

    // Load client.clientdb (active list)
    let mut active_set: HashSet<i64> = HashSet::new();
    if let Some(cdoc) = client
        .database("client")
        .collection::<Document>("clientdb")
        .find_one(doc! { "client": "client" })
        .await?
    {
        if let Ok(arr) = cdoc.get_array("user_client") {
            for item in arr {
                if let Some(v) = item.as_i64().or_else(|| item.as_i32().map(|x| x as i64)) {
                    active_set.insert(v);
                }
            }
        }
    }

    // Load utils.revoke
    let mut revoked_set: HashSet<i64> = HashSet::new();
    if let Some(rdoc) = client
        .database("utils")
        .collection::<Document>("revoke")
        .find_one(doc! { "revoke": "revoke" })
        .await?
    {
        if let Ok(arr) = rdoc.get_array("revokers") {
            for item in arr {
                if let Some(v) = item.as_i64().or_else(|| item.as_i32().map(|x| x as i64)) {
                    revoked_set.insert(v);
                }
            }
        }
    }

    // Load expired.waktuhabis.users
    let exp_docs: Vec<Document> = client
        .database("expired")
        .collection::<Document>("waktuhabis.users")
        .find(doc! {})
        .await?
        .try_collect()
        .await?;
    let mut exp_map: HashMap<i64, DateTime<Utc>> = HashMap::new();
    for d in exp_docs {
        if let Some(uid) = get_i64(&d, "_id") {
            if let Ok(dt) = d.get_datetime("date_id") {
                exp_map.insert(uid, dt.to_chrono());
            } else if let Ok(dt) = d.get_datetime("expire_date") {
                exp_map.insert(uid, dt.to_chrono());
            }
        }
    }

    // Load utils.plan
    let plan_docs: Vec<Document> = client
        .database("utils")
        .collection::<Document>("plan")
        .find(doc! {})
        .await?
        .try_collect()
        .await?;
    let mut plan_map: HashMap<i64, String> = HashMap::new();
    for d in plan_docs {
        if let Some(uid) = get_i64(&d, "user_id") {
            if let Ok(p) = d.get_str("plan") {
                plan_map.insert(uid, p.to_string());
            }
        }
    }

    let mut active_ok = 0usize;
    let mut expired_list: Vec<(i64, String, String, bool, bool)> = Vec::new();
    let mut no_exp_list: Vec<(i64, String, bool, bool)> = Vec::new();
    let mut pro_active = 0usize;
    let mut std_active = 0usize;

    for d in &ubot_docs {
        let Some(uid) = get_i64(d, "user_id") else {
            continue;
        };
        let plan = plan_map.get(&uid).cloned().unwrap_or_else(|| "join".into());
        let in_clientdb = active_set.contains(&uid);
        let is_revoked = revoked_set.contains(&uid);
        match exp_map.get(&uid) {
            Some(exp) if *exp > server_now => {
                active_ok += 1;
                if plan.to_ascii_lowercase().contains("pro") {
                    pro_active += 1;
                } else {
                    std_active += 1;
                }
            }
            Some(exp) => {
                expired_list.push((
                    uid,
                    plan,
                    exp.format("%Y-%m-%d %H:%M UTC").to_string(),
                    in_clientdb,
                    is_revoked,
                ));
            }
            None => {
                no_exp_list.push((uid, plan, in_clientdb, is_revoked));
            }
        }
    }

    expired_list.sort_by(|a, b| a.2.cmp(&b.2));

    println!("\n=== RINGKASAN CLIENT (client.ubotdb) ===");
    println!("Total di client.ubotdb : {}", ubot_docs.len());
    println!("Total di clientdb list : {}", active_set.len());
    println!("Total di utils.revoke  : {}", revoked_set.len());
    println!("Masih AKTIF (EXP > now): {} (Riaa: {}, Riaa Pro: {})", active_ok, std_active, pro_active);
    println!("EXP SUDAH HABIS        : {}", expired_list.len());
    println!("TIDAK PUNYA DATA EXP   : {}", no_exp_list.len());

    if !expired_list.is_empty() {
        println!("\n--- Daftar Client dengan EXP Sudah Habis ---");
        for (uid, plan, exp, in_cdb, rev) in &expired_list {
            println!("  UID={uid} | plan={plan} | exp={exp} | in_clientdb={in_cdb} | revoked={rev}");
        }
    }
    if !no_exp_list.is_empty() {
        println!("\n--- Daftar Client Tanpa Data EXP ---");
        for (uid, plan, in_cdb, rev) in &no_exp_list {
            println!("  UID={uid} | plan={plan} | in_clientdb={in_cdb} | revoked={rev}");
        }
    }

    Ok(())
}

async fn run_inspect_filters_wlcm(client: &MongoClient) -> Result<()> {
    for (db_name, coll_name) in [
        ("bot", "filtertextsample"),
        ("bot", "filtertext"),
        ("bot", "filterbuttonsample"),
        ("bot", "filterbutton"),
        ("ubot", "welcomecek"),
        ("bot", "welcomecek"),
        ("bot", "welcometext"),
        ("bot", "welcome"),
    ] {
        let docs: Vec<Document> = client
            .database(db_name)
            .collection::<Document>(coll_name)
            .find(doc! {})
            .await?
            .try_collect()
            .await?;
        println!("\n=== {db_name}.{coll_name} ({} docs) ===", docs.len());
        for d in docs {
            let s = format!("{d:?}");
            let truncated: String = s.chars().take(260).collect();
            println!("  {truncated}");
        }
    }
    Ok(())
}

async fn run_clean_filter_641527902(client: &MongoClient) -> Result<()> {
    let target_key = "641527902";
    for coll_name in ["filtertextsample", "filtertext", "filterbuttonsample", "filterbutton"] {
        let coll = client.database("bot").collection::<Document>(coll_name);
        let docs: Vec<Document> = coll.find(doc! {}).await?.try_collect().await?;
        let mut modified = 0usize;
        for d in docs {
            let Some(id_val) = d.get("_id").cloned() else {
                continue;
            };
            let mut unset_doc = Document::new();
            for (top_k, top_v) in &d {
                if top_k == target_key {
                    unset_doc.insert(top_k.clone(), "");
                } else if let bson::Bson::Document(sub) = top_v {
                    for sub_k in sub.keys() {
                        if sub_k == target_key {
                            unset_doc.insert(format!("{top_k}.{sub_k}"), "");
                        }
                    }
                }
            }
            if !unset_doc.is_empty() {
                coll.update_one(doc! { "_id": id_val }, doc! { "$unset": unset_doc })
                    .await?;
                modified += 1;
            }
        }
        println!("[CLEAN] bot.{coll_name}: removed key '{target_key}' from {modified} docs");
    }
    Ok(())
}

async fn run_clean_stale_prem(client: &MongoClient) -> Result<()> {
    use chrono::{DateTime, Utc};
    use std::collections::HashMap;

    let hello = client.database("admin").run_command(doc! { "hello": 1 }).await?;
    let server_now: DateTime<Utc> = hello
        .get_datetime("localTime")
        .map(|dt| dt.to_chrono())
        .unwrap_or_else(|_| Utc::now());
    println!("[INFO] MongoDB Atlas UTC time: {}", server_now.format("%Y-%m-%d %H:%M:%S UTC"));

    let akses_coll = client.database("bot").collection::<Document>("akses");
    let Some(akses_doc) = akses_coll.find_one(doc! { "sudo": "sudo" }).await? else {
        println!("[INFO] bot.akses tidak ditemukan.");
        return Ok(());
    };
    let prem_uids: Vec<i64> = akses_doc
        .get_array("sudoers")
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_i64().or_else(|| v.as_i32().map(|x| x as i64)))
                .collect()
        })
        .unwrap_or_default();

    let exp_docs: Vec<Document> = client
        .database("expired")
        .collection::<Document>("waktuhabis.users")
        .find(doc! {})
        .await?
        .try_collect()
        .await?;
    let mut exp_map: HashMap<i64, DateTime<Utc>> = HashMap::new();
    for d in exp_docs {
        if let Some(uid) = get_i64(&d, "_id") {
            if let Ok(dt) = d.get_datetime("date_id") {
                exp_map.insert(uid, dt.to_chrono());
            }
        }
    }

    let mut kept: Vec<i64> = Vec::new();
    let mut removed_no_exp: Vec<i64> = Vec::new();
    let mut removed_expired: Vec<i64> = Vec::new();

    for uid in &prem_uids {
        match exp_map.get(uid) {
            Some(exp) if *exp > server_now => kept.push(*uid),
            Some(_) => removed_expired.push(*uid),
            None => removed_no_exp.push(*uid),
        }
    }

    let kept_bson: Vec<bson::Bson> = kept.iter().map(|&u| bson::Bson::Int64(u)).collect();
    akses_coll
        .update_one(
            doc! { "sudo": "sudo" },
            doc! { "$set": { "sudoers": kept_bson } },
        )
        .await?;

    println!("=== HASIL PEMBERSIHAN bot.akses (PREM) ===");
    println!("Total prem sebelum  : {}", prem_uids.len());
    println!("Dihapus (tanpa EXP) : {}", removed_no_exp.len());
    println!("Dihapus (EXP habis) : {}", removed_expired.len());
    println!("Dipertahankan (aktif): {}", kept.len());
    if !kept.is_empty() {
        println!("UID dipertahankan   : {:?}", kept);
    }
    Ok(())
}

