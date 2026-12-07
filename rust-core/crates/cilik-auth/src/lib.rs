pub mod phone;
pub mod qr;

pub use phone::{normalize_phone_number, sanitize_otp_code, SentCodeDelivery};
pub use qr::{build_tg_login_url, render_qr_png_bytes, render_qr_png_data_url};

use anyhow::{anyhow, Context, Result};
use cilik_session::{encode_kurigram_session, DecodedKurigramSession, PortableSessionSnapshot};
use dashmap::DashMap;
use grammers_client::client::PasswordToken;
use grammers_client::Client;
use grammers_mtsender::{InvocationError, SenderPool};
use grammers_session::storages::MemorySession;
use grammers_session::Session;
use grammers_tl_types as tl;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use tracing::{info, warn};

/// Result of a completed authentication flow (either QR or Phone/Email OTP + optional 2FA).
#[derive(Debug, Clone)]
pub struct CompletedAuth {
    pub user_id: i64,
    pub api_id: i32,
    pub api_hash: String,
    pub session_string: String,
    pub grammers_snapshot_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AuthStepOutcome {
    CodeSent {
        delivery: SentCodeDelivery,
        timeout_secs: i32,
        can_resend: bool,
        instruction_id: String,
    },
    SetupEmailSent {
        email_pattern: String,
        length: i32,
    },
    QrPending {
        login_url: String,
        qr_data_url: String,
        expires_at: i32,
    },
    PasswordRequired {
        hint: Option<String>,
    },
    Authorized {
        user_id: i64,
        first_name: String,
    },
}

struct PendingAuthEntry {
    client: Client,
    session: Arc<MemorySession>,
    runner_handle: JoinHandle<()>,
    api_id: i32,
    api_hash: String,
    phone_number: Option<String>,
    phone_code_hash: Option<String>,
    delivery: Option<SentCodeDelivery>,
    created_at: Instant,
}

impl Drop for PendingAuthEntry {
    fn drop(&mut self) {
        self.client.disconnect();
        self.runner_handle.abort();
    }
}

/// Manages temporary in-memory Telegram login sessions (QR Code & Phone/Email OTP + native SRP 2FA).
/// Automatically cleans up stale sessions after 6 minutes — zero `.session` files left on disk.
pub struct AuthManager {
    pending: Arc<DashMap<i64, PendingAuthEntry>>,
}

impl Default for AuthManager {
    fn default() -> Self {
        Self::new()
    }
}

impl AuthManager {
    pub fn new() -> Self {
        let pending: Arc<DashMap<i64, PendingAuthEntry>> = Arc::new(DashMap::new());
        let reaper_map = Arc::clone(&pending);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let cutoff = Duration::from_secs(360);
                let stale_keys: Vec<i64> = reaper_map
                    .iter()
                    .filter(|entry| entry.value().created_at.elapsed() > cutoff)
                    .map(|entry| *entry.key())
                    .collect();
                for k in stale_keys {
                    reaper_map.remove(&k);
                }
            }
        });
        Self { pending }
    }

    async fn spawn_temp_client(
        &self,
        api_id: i32,
    ) -> Result<(Client, Arc<MemorySession>, JoinHandle<()>)> {
        let session = Arc::new(MemorySession::default());
        let pool = SenderPool::new(Arc::clone(&session), api_id);
        let client = Client::new(pool.handle);
        let runner = pool.runner;
        let runner_handle = tokio::spawn(async move {
            runner.run().await;
        });
        Ok((client, session, runner_handle))
    }

    pub fn cancel(&self, user_id: i64) {
        self.pending.remove(&user_id);
    }

    // ==================== 1. QR CODE LOGIN (`auth.ExportLoginToken`) ====================

    /// Start a QR-code login session (100% immune to missing SMS/OTP & email blocks).
    pub async fn start_qr_login(
        &self,
        user_id: i64,
        api_id: i32,
        api_hash: &str,
    ) -> Result<AuthStepOutcome> {
        self.pending.remove(&user_id);
        let (client, session, runner_handle) = self.spawn_temp_client(api_id).await?;

        let req = tl::functions::auth::ExportLoginToken {
            api_id,
            api_hash: api_hash.to_string(),
            except_ids: vec![],
        };
        let resp = client
            .invoke(&req)
            .await
            .context("auth.ExportLoginToken failed")?;

        let outcome = match resp {
            tl::enums::auth::LoginToken::Token(tok) => {
                let login_url = build_tg_login_url(&tok.token);
                let qr_data_url = render_qr_png_data_url(&login_url)?;
                AuthStepOutcome::QrPending {
                    login_url,
                    qr_data_url,
                    expires_at: tok.expires,
                }
            }
            tl::enums::auth::LoginToken::MigrateTo(mig) => {
                session
                    .set_home_dc_id(mig.dc_id)
                    .await
                    .map_err(|e| anyhow!("Failed setting migrated home DC: {e}"))?;
                let imported = client
                    .invoke_in_dc(
                        mig.dc_id,
                        &tl::functions::auth::ImportLoginToken { token: mig.token },
                    )
                    .await
                    .context("auth.ImportLoginToken on migrated DC failed")?;
                match imported {
                    tl::enums::auth::LoginToken::Token(tok) => {
                        let login_url = build_tg_login_url(&tok.token);
                        let qr_data_url = render_qr_png_data_url(&login_url)?;
                        AuthStepOutcome::QrPending {
                            login_url,
                            qr_data_url,
                            expires_at: tok.expires,
                        }
                    }
                    _ => return Err(anyhow!("Unexpected QR migration response")),
                }
            }
            tl::enums::auth::LoginToken::Success(_) => AuthStepOutcome::Authorized {
                user_id,
                first_name: "User".to_string(),
            },
        };

        self.pending.insert(
            user_id,
            PendingAuthEntry {
                client,
                session,
                runner_handle,
                api_id,
                api_hash: api_hash.to_string(),
                phone_number: None,
                phone_code_hash: None,
                delivery: None,
                created_at: Instant::now(),
            },
        );

        Ok(outcome)
    }

    /// Poll QR login progress. Returns `(AuthStepOutcome, Option<CompletedAuth>)`.
    pub async fn poll_qr_login(
        &self,
        user_id: i64,
    ) -> Result<(AuthStepOutcome, Option<CompletedAuth>)> {
        let (client, session, api_id, api_hash) = {
            let entry = self
                .pending
                .get(&user_id)
                .ok_or_else(|| anyhow!("Sesi QR tidak ditemukan atau sudah kedaluwarsa."))?;
            (
                entry.client.clone(),
                Arc::clone(&entry.session),
                entry.api_id,
                entry.api_hash.clone(),
            )
        };

        let req = tl::functions::auth::ExportLoginToken {
            api_id,
            api_hash,
            except_ids: vec![],
        };

        match client.invoke(&req).await {
            Ok(tl::enums::auth::LoginToken::Token(tok)) => {
                let login_url = build_tg_login_url(&tok.token);
                let qr_data_url = render_qr_png_data_url(&login_url)?;
                Ok((
                    AuthStepOutcome::QrPending {
                        login_url,
                        qr_data_url,
                        expires_at: tok.expires,
                    },
                    None,
                ))
            }
            Ok(tl::enums::auth::LoginToken::MigrateTo(mig)) => {
                let _ = session.set_home_dc_id(mig.dc_id).await;
                match client
                    .invoke_in_dc(
                        mig.dc_id,
                        &tl::functions::auth::ImportLoginToken { token: mig.token },
                    )
                    .await
                {
                    Ok(tl::enums::auth::LoginToken::Success(succ)) => {
                        let (outcome, completed) =
                            self.finalize_authorization(user_id, succ.authorization).await?;
                        Ok((outcome, Some(completed)))
                    }
                    Err(e) if e.is("SESSION_PASSWORD_NEEDED") => {
                        let hint = fetch_2fa_hint(&client).await;
                        Ok((AuthStepOutcome::PasswordRequired { hint }, None))
                    }
                    Err(e) => Err(anyhow!("QR DC migration failed: {e}")),
                    Ok(_) => Err(anyhow!("QR migration returned unexpected state")),
                }
            }
            Ok(tl::enums::auth::LoginToken::Success(succ)) => {
                let (outcome, completed) =
                    self.finalize_authorization(user_id, succ.authorization).await?;
                Ok((outcome, Some(completed)))
            }
            Err(e) if e.is("SESSION_PASSWORD_NEEDED") => {
                let hint = fetch_2fa_hint(&client).await;
                Ok((AuthStepOutcome::PasswordRequired { hint }, None))
            }
            Err(e) => Err(anyhow!("Gagal memeriksa status QR: {e}")),
        }
    }

    // ==================== 2. PHONE / EMAIL OTP LOGIN ====================

    /// Send OTP code with phone normalization, automatic `303 DC_MIGRATE`, and full
    /// `SentCodeType` inspection (APP, SMS, CALL, EMAIL_CODE, SETUP_EMAIL_REQUIRED, FRAGMENT_SMS).
    pub async fn start_phone_login(
        &self,
        user_id: i64,
        api_id: i32,
        api_hash: &str,
        raw_phone: &str,
    ) -> Result<AuthStepOutcome> {
        let phone = normalize_phone_number(raw_phone)?;
        self.pending.remove(&user_id);

        let (client, session, runner_handle) = self.spawn_temp_client(api_id).await?;
        let req = tl::functions::auth::SendCode {
            phone_number: phone.clone(),
            api_id,
            api_hash: api_hash.to_string(),
            settings: tl::enums::CodeSettings::Settings(tl::types::CodeSettings {
                allow_flashcall: false,
                current_number: false,
                allow_app_hash: false,
                allow_missed_call: false,
                allow_firebase: false,
                unknown_number: false,
                logout_tokens: None,
                token: None,
                app_sandbox: None,
            }),
        };

        let resp = match client.invoke(&req).await {
            Ok(r) => r,
            Err(InvocationError::Rpc(err)) if err.code == 303 => {
                let new_dc_id = err
                    .value
                    .ok_or_else(|| anyhow!("DC migrate without target DC id"))?
                    as i32;
                session
                    .set_home_dc_id(new_dc_id)
                    .await
                    .map_err(|e| anyhow!("Failed setting migrated home DC: {e}"))?;
                client
                    .invoke_in_dc(new_dc_id, &req)
                    .await
                    .context("auth.SendCode failed after DC migration")?
            }
            Err(e) => return Err(anyhow!("auth.SendCode gagal: {e}")),
        };

        let (phone_code_hash, delivery, timeout_secs, can_resend) = match resp {
            tl::enums::auth::SentCode::Code(sc) => {
                let delivery = SentCodeDelivery::from_tl(&sc.r#type);
                let timeout = sc.timeout.unwrap_or(60);
                let can_resend = sc.next_type.is_some();
                (sc.phone_code_hash, delivery, timeout, can_resend)
            }
            tl::enums::auth::SentCode::Success(succ) => {
                self.pending.insert(
                    user_id,
                    PendingAuthEntry {
                        client,
                        session,
                        runner_handle,
                        api_id,
                        api_hash: api_hash.to_string(),
                        phone_number: Some(phone),
                        phone_code_hash: None,
                        delivery: None,
                        created_at: Instant::now(),
                    },
                );
                let (outcome, _) = self
                    .finalize_authorization(user_id, succ.authorization)
                    .await?;
                return Ok(outcome);
            }
            tl::enums::auth::SentCode::PaymentRequired(_) => {
                return Err(anyhow!(
                    "Telegram mewajibkan pembayaran SMS untuk nomor ini. Gunakan tab Login via QR Code (100% gratis & tanpa SMS)!"
                ));
            }
        };

        let instruction_id = delivery.indonesian_instruction();
        self.pending.insert(
            user_id,
            PendingAuthEntry {
                client,
                session,
                runner_handle,
                api_id,
                api_hash: api_hash.to_string(),
                phone_number: Some(phone),
                phone_code_hash: Some(phone_code_hash),
                delivery: Some(delivery.clone()),
                created_at: Instant::now(),
            },
        );

        Ok(AuthStepOutcome::CodeSent {
            delivery,
            timeout_secs,
            can_resend,
            instruction_id,
        })
    }

    /// Force Telegram to fallback to the next delivery channel (e.g. App -> SMS/Call/Email).
    pub async fn resend_phone_code(&self, user_id: i64) -> Result<AuthStepOutcome> {
        let (client, phone_number, phone_code_hash) = {
            let entry = self
                .pending
                .get(&user_id)
                .ok_or_else(|| anyhow!("Sesi OTP tidak ditemukan."))?;
            (
                entry.client.clone(),
                entry
                    .phone_number
                    .clone()
                    .ok_or_else(|| anyhow!("Nomor telepon tidak tersedia pada sesi ini."))?,
                entry
                    .phone_code_hash
                    .clone()
                    .ok_or_else(|| anyhow!("phone_code_hash tidak tersedia."))?,
            )
        };

        let resp = client
            .invoke(&tl::functions::auth::ResendCode {
                phone_number,
                phone_code_hash,
                reason: None,
            })
            .await
            .context("auth.ResendCode failed")?;

        match resp {
            tl::enums::auth::SentCode::Code(sc) => {
                let delivery = SentCodeDelivery::from_tl(&sc.r#type);
                let instruction_id = delivery.indonesian_instruction();
                let timeout_secs = sc.timeout.unwrap_or(60);
                let can_resend = sc.next_type.is_some();

                if let Some(mut entry) = self.pending.get_mut(&user_id) {
                    entry.phone_code_hash = Some(sc.phone_code_hash);
                    entry.delivery = Some(delivery.clone());
                }

                Ok(AuthStepOutcome::CodeSent {
                    delivery,
                    timeout_secs,
                    can_resend,
                    instruction_id,
                })
            }
            tl::enums::auth::SentCode::Success(succ) => {
                let (outcome, _) = self
                    .finalize_authorization(user_id, succ.authorization)
                    .await?;
                Ok(outcome)
            }
            tl::enums::auth::SentCode::PaymentRequired(_) => Err(anyhow!(
                "Telegram meminta biaya SMS. Silakan gunakan tab Login via QR Code."
            )),
        }
    }

    /// Handle `SETUP_EMAIL_REQUIRED`: request Telegram to send verification code to user's email.
    pub async fn send_setup_email_code(&self, user_id: i64, email: &str) -> Result<AuthStepOutcome> {
        let (client, phone_number, phone_code_hash) = {
            let entry = self
                .pending
                .get(&user_id)
                .ok_or_else(|| anyhow!("Sesi login tidak ditemukan."))?;
            (
                entry.client.clone(),
                entry
                    .phone_number
                    .clone()
                    .ok_or_else(|| anyhow!("Nomor telepon tidak ada."))?,
                entry
                    .phone_code_hash
                    .clone()
                    .ok_or_else(|| anyhow!("phone_code_hash tidak ada."))?,
            )
        };

        let resp = client
            .invoke(&tl::functions::account::SendVerifyEmailCode {
                purpose: tl::enums::EmailVerifyPurpose::LoginSetup(
                    tl::types::EmailVerifyPurposeLoginSetup {
                        phone_number,
                        phone_code_hash,
                    },
                ),
                email: email.trim().to_string(),
            })
            .await
            .context("account.SendVerifyEmailCode failed")?;

        let tl::enums::account::SentEmailCode::Code(sent) = resp;
        Ok(AuthStepOutcome::SetupEmailSent {
            email_pattern: sent.email_pattern,
            length: sent.length,
        })
    }

    /// Complete `SETUP_EMAIL_REQUIRED` by verifying the email code, then trigger phone OTP again.
    pub async fn verify_setup_email_code(
        &self,
        user_id: i64,
        raw_code: &str,
    ) -> Result<AuthStepOutcome> {
        let code = sanitize_otp_code(raw_code)?;
        let (client, phone_number, phone_code_hash) = {
            let entry = self
                .pending
                .get(&user_id)
                .ok_or_else(|| anyhow!("Sesi login tidak ditemukan."))?;
            (
                entry.client.clone(),
                entry
                    .phone_number
                    .clone()
                    .ok_or_else(|| anyhow!("Nomor telepon tidak ada."))?,
                entry
                    .phone_code_hash
                    .clone()
                    .ok_or_else(|| anyhow!("phone_code_hash tidak ada."))?,
            )
        };

        client
            .invoke(&tl::functions::account::VerifyEmail {
                purpose: tl::enums::EmailVerifyPurpose::LoginSetup(
                    tl::types::EmailVerifyPurposeLoginSetup {
                        phone_number,
                        phone_code_hash,
                    },
                ),
                verification: tl::enums::EmailVerification::Code(
                    tl::types::EmailVerificationCode { code },
                ),
            })
            .await
            .context("account.VerifyEmail failed")?;

        self.resend_phone_code(user_id).await
    }

    /// Submit OTP code (automatically routes `EmailCode` vs standard `phone_code`).
    pub async fn verify_otp_code(
        &self,
        user_id: i64,
        raw_code: &str,
    ) -> Result<(AuthStepOutcome, Option<CompletedAuth>)> {
        let clean_code = sanitize_otp_code(raw_code)?;
        let (client, phone_number, phone_code_hash, is_email) = {
            let entry = self
                .pending
                .get(&user_id)
                .ok_or_else(|| anyhow!("Sesi OTP tidak ditemukan atau sudah kedaluwarsa."))?;
            let is_email = matches!(entry.delivery, Some(SentCodeDelivery::EmailCode { .. }));
            (
                entry.client.clone(),
                entry
                    .phone_number
                    .clone()
                    .ok_or_else(|| anyhow!("Nomor telepon tidak tersedia."))?,
                entry
                    .phone_code_hash
                    .clone()
                    .ok_or_else(|| anyhow!("phone_code_hash tidak tersedia."))?,
                is_email,
            )
        };

        let req = if is_email {
            tl::functions::auth::SignIn {
                phone_number,
                phone_code_hash,
                phone_code: None,
                email_verification: Some(tl::enums::EmailVerification::Code(
                    tl::types::EmailVerificationCode { code: clean_code },
                )),
            }
        } else {
            tl::functions::auth::SignIn {
                phone_number,
                phone_code_hash,
                phone_code: Some(clean_code),
                email_verification: None,
            }
        };

        match client.invoke(&req).await {
            Ok(auth_resp) => {
                let (outcome, completed) = self.finalize_authorization(user_id, auth_resp).await?;
                Ok((outcome, Some(completed)))
            }
            Err(e) if e.is("SESSION_PASSWORD_NEEDED") => {
                let hint = fetch_2fa_hint(&client).await;
                Ok((AuthStepOutcome::PasswordRequired { hint }, None))
            }
            Err(e) => Err(anyhow!("Verifikasi OTP gagal: {e}")),
        }
    }

    /// Complete 2FA verification using native `grammers-client` SRP (`Client::check_password`).
    pub async fn verify_2fa_password(
        &self,
        user_id: i64,
        password: &str,
    ) -> Result<(AuthStepOutcome, CompletedAuth)> {
        let client = {
            let entry = self
                .pending
                .get(&user_id)
                .ok_or_else(|| anyhow!("Sesi 2FA tidak ditemukan atau sudah kedaluwarsa."))?;
            entry.client.clone()
        };

        let tl::enums::account::Password::Password(pwd_info) = client
            .invoke(&tl::functions::account::GetPassword {})
            .await
            .context("Failed to fetch 2FA SRP parameters")?;

        let user = client
            .check_password(PasswordToken::new(pwd_info), password.as_bytes())
            .await
            .map_err(|e| anyhow!("Kata sandi 2FA salah atau ditolak Telegram: {e}"))?;

        let tg_user_id = user.id().bare_id_unchecked();
        let first_name = user.first_name().unwrap_or("User").to_string();
        self.export_completed_session(user_id, tg_user_id, first_name)
    }

    async fn finalize_authorization(
        &self,
        requester_user_id: i64,
        auth: tl::enums::auth::Authorization,
    ) -> Result<(AuthStepOutcome, CompletedAuth)> {
        let (tg_user_id, first_name) = match auth {
            tl::enums::auth::Authorization::Authorization(a) => match a.user {
                tl::enums::User::User(u) => (
                    u.id,
                    u.first_name.unwrap_or_else(|| "User".to_string()),
                ),
                tl::enums::User::Empty(e) => (e.id, "User".to_string()),
            },
            tl::enums::auth::Authorization::SignUpRequired(_) => {
                return Err(anyhow!(
                    "Nomor telepon ini belum terdaftar di Telegram. Daftar dulu lewat aplikasi resmi Telegram."
                ));
            }
        };

        self.export_completed_session(requester_user_id, tg_user_id, first_name)
    }

    fn export_completed_session(
        &self,
        requester_user_id: i64,
        tg_user_id: i64,
        first_name: String,
    ) -> Result<(AuthStepOutcome, CompletedAuth)> {
        let (_, entry) = self
            .pending
            .remove(&requester_user_id)
            .ok_or_else(|| anyhow!("Pending auth session missing during finalization"))?;

        let home_dc = entry
            .session
            .home_dc_id()
            .map_err(|e| anyhow!("Session home_dc_id error: {e}"))?;
        let dc_opt = entry
            .session
            .dc_option(home_dc)
            .map_err(|e| anyhow!("Session dc_option error: {e}"))?
            .ok_or_else(|| anyhow!("Missing DC option for home_dc {home_dc}"))?;
        let auth_key = dc_opt
            .auth_key
            .ok_or_else(|| anyhow!("Missing negotiated auth_key on home_dc {home_dc}"))?;

        let decoded = DecodedKurigramSession {
            dc_id: home_dc as u8,
            api_id: entry.api_id as u32,
            test_mode: false,
            auth_key,
            user_id: tg_user_id as u64,
            is_bot: false,
        };

        let session_string = encode_kurigram_session(&decoded);
        let grammers_snapshot_b64 =
            PortableSessionSnapshot::from_kurigram(&decoded).to_base64_json()?;

        info!(
            user_id = tg_user_id,
            home_dc,
            "Successfully completed Telegram authentication and exported portable session"
        );

        let completed = CompletedAuth {
            user_id: tg_user_id,
            api_id: entry.api_id,
            api_hash: entry.api_hash.clone(),
            session_string,
            grammers_snapshot_b64,
        };

        Ok((
            AuthStepOutcome::Authorized {
                user_id: tg_user_id,
                first_name,
            },
            completed,
        ))
    }
}

async fn fetch_2fa_hint(client: &Client) -> Option<String> {
    match client.invoke(&tl::functions::account::GetPassword {}).await {
        Ok(tl::enums::account::Password::Password(p)) => p.hint,
        Err(e) => {
            warn!("Could not fetch 2FA hint: {e}");
            None
        }
    }
}
