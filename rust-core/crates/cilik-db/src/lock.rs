use crate::AppDatabase;
use anyhow::{anyhow, Result};
use bson::{doc, DateTime as BsonDateTime, Document};
use chrono::{Duration as ChronoDuration, Utc};
use mongodb::Collection;
use std::time::Duration;
use tokio::task::JoinHandle;
use tracing::{error, info, warn};
use uuid::Uuid;

const LOCK_ID: &str = "cilik_primary_instance";

/// Distributed Lease Lock stored in MongoDB (`client.system_lock`).
/// Prevents two VPS servers from simultaneously connecting with the same MTProto `auth_key`s
/// (which would trigger Telegram `AUTH_KEY_DUPLICATED` and revoke all 200+ customer sessions).
pub struct InstanceLock {
    db: AppDatabase,
    instance_id: String,
    ttl_secs: u64,
    heartbeat_handle: Option<JoinHandle<()>>,
}

impl InstanceLock {
    /// Attempt to acquire exclusive ownership of the cluster.
    /// Succeeds only if no other VPS holds a non-expired lease.
    pub async fn acquire(db: AppDatabase, ttl_secs: u64) -> Result<Self> {
        let instance_id = format!(
            "{}-{}",
            std::env::var("HOSTNAME")
                .or_else(|_| std::env::var("COMPUTERNAME"))
                .unwrap_or_else(|_| "vps".to_string()),
            &Uuid::new_v4().to_string()[..8]
        );
        let coll: Collection<Document> = db.db_client().collection("system_lock");
        let now = Utc::now();
        let expires_at = now + ChronoDuration::seconds(ttl_secs as i64);

        let now_bson = BsonDateTime::from_chrono(now);
        let exp_bson = BsonDateTime::from_chrono(expires_at);

        // Try taking an expired or unowned lock atomically
        let res = coll
            .update_one(
                doc! {
                    "_id": LOCK_ID,
                    "$or": [
                        { "expires_at": { "$lt": now_bson } },
                        { "instance_id": &instance_id }
                    ]
                },
                doc! {
                    "$set": {
                        "instance_id": &instance_id,
                        "acquired_at": now_bson,
                        "expires_at": exp_bson,
                    }
                },
            )
            .await?;

        if res.matched_count == 0 {
            // Maybe the document does not exist yet — try atomic insert
            let insert_res = coll
                .insert_one(doc! {
                    "_id": LOCK_ID,
                    "instance_id": &instance_id,
                    "acquired_at": now_bson,
                    "expires_at": exp_bson,
                })
                .await;

            if let Err(err) = insert_res {
                let holder = coll
                    .find_one(doc! { "_id": LOCK_ID })
                    .await
                    .ok()
                    .flatten()
                    .and_then(|d| d.get_str("instance_id").ok().map(|s| s.to_string()))
                    .unwrap_or_else(|| "unknown".to_string());
                return Err(anyhow!(
                    "ABORTING STARTUP (AUTH_KEY_DUPLICATED protection): Another VPS instance '{holder}' currently holds the active lock ({err}). Stop the old VPS or wait {}s for its lease to expire.",
                    ttl_secs
                ));
            }
        }

        info!(
            instance_id = %instance_id,
            ttl_secs,
            "Acquired distributed MongoDB instance lock"
        );

        let hb_db = db.clone();
        let hb_id = instance_id.clone();
        let refresh_every = Duration::from_secs((ttl_secs / 3).max(3));

        let heartbeat_handle = tokio::spawn(async move {
            let coll: Collection<Document> = hb_db.db_client().collection("system_lock");
            loop {
                tokio::time::sleep(refresh_every).await;
                let new_exp =
                    BsonDateTime::from_chrono(Utc::now() + ChronoDuration::seconds(ttl_secs as i64));
                match coll
                    .update_one(
                        doc! { "_id": LOCK_ID, "instance_id": &hb_id },
                        doc! { "$set": { "expires_at": new_exp } },
                    )
                    .await
                {
                    Ok(r) if r.matched_count == 0 => {
                        error!(
                            instance_id = %hb_id,
                            "Lost distributed instance lock! Another instance may have taken over."
                        );
                    }
                    Err(e) => warn!("Instance lock heartbeat error: {e}"),
                    _ => {}
                }
            }
        });

        Ok(Self {
            db,
            instance_id,
            ttl_secs,
            heartbeat_handle: Some(heartbeat_handle),
        })
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    /// Gracefully release lock on shutdown so a replacement VPS can boot immediately.
    pub async fn release(mut self) {
        if let Some(handle) = self.heartbeat_handle.take() {
            handle.abort();
        }
        let coll: Collection<Document> = self.db.db_client().collection("system_lock");
        let _ = coll
            .delete_one(doc! { "_id": LOCK_ID, "instance_id": &self.instance_id })
            .await;
        info!(
            instance_id = %self.instance_id,
            ttl = self.ttl_secs,
            "Released distributed MongoDB instance lock"
        );
    }
}
