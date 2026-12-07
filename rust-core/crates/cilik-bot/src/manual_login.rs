use crate::BotManager;
use cilik_auth::{AuthStepOutcome, CompletedAuth, SentCodeDelivery};
use cilik_db::UserbotRecord;
use cilik_plugins::plugins::escape_html;
use serde_json::{json, Value};
use std::time::Instant;
use tracing::warn;

#[derive(Debug, Clone)]
pub(crate) enum ManualLoginState {
    AwaitPhone { api_id: i32, api_hash: String },
    AwaitEmail,
    AwaitEmailCode,
    AwaitOtp,
    AwaitPassword,
}

impl BotManager {
    /// Start manual `/buatbot <api_id> <api_hash>` login flow in Bot PM (v1 parity).
    pub async fn start_manual_buatbot(
        &self,
        chat_id: i64,
        user_id: i64,
        raw_api_id: &str,
        raw_api_hash: &str,
    ) {
        let Ok(api_id) = raw_api_id.trim().parse::<i32>() else {
            let _ = self
                .send_html(
                    chat_id,
                    "<b>Format API ID salah.</b>\n<code>api_id</code> harus berupa angka.\n\nContoh: <code>/buatbot 1234567 1a2b3c4d5e6f7g8h9i0j1k2l3m4n5o6p</code>",
                )
                .await;
            return;
        };
        if api_id <= 0 {
            let _ = self
                .send_html(chat_id, "<b>Format API ID salah.</b>\n<code>api_id</code> harus lebih besar dari 0.")
                .await;
            return;
        }

        let api_hash = raw_api_hash.trim().to_string();
        if api_hash.len() != 32 || !api_hash.chars().all(|c| c.is_ascii_hexdigit()) {
            let _ = self
                .send_html(
                    chat_id,
                    "<b>Format API Hash salah.</b>\n<code>api_hash</code> harus berupa 32 karakter heksadesimal.\n\nContoh: <code>/buatbot 1234567 1a2b3c4d5e6f7g8h9i0j1k2l3m4n5o6p</code>",
                )
                .await;
            return;
        }

        self.note_editor_states.remove(&user_id);
        self.manual_login_states.insert(
            user_id,
            (
                ManualLoginState::AwaitPhone { api_id, api_hash },
                Instant::now(),
            ),
        );

        let reply_kb = json!({
            "keyboard": [[{"text": "Kirim Nomor Telepon", "request_contact": true}]],
            "resize_keyboard": true,
            "one_time_keyboard": true
        });
        let _ = self
            .send_html_with_markup(
                chat_id,
                "Silakan kirim nomor telepon Telegram Anda menggunakan tombol di bawah ini, atau ketik langsung dengan kode negara (contoh: <code>+6281234567890</code>).\n\nKetik <code>/cancel</code> untuk membatalkan.",
                Some(reply_kb),
            )
            .await;
    }

    /// Handle incoming Bot PM message when user is in a manual `/buatbot` session.
    /// Returns `true` if the message was consumed.
    pub async fn handle_manual_login_message(&self, msg: &Value, chat_id: i64, user_id: i64) -> bool {
        let Some(state) = self.manual_login_states.get(&user_id).map(|e| e.0.clone()) else {
            return false;
        };

        let text_opt = msg.get("text").and_then(|v| v.as_str()).map(str::trim);
        if let Some(t) = text_opt {
            if t.eq_ignore_ascii_case("/cancel") || t.eq_ignore_ascii_case("batal") {
                self.manual_login_states.remove(&user_id);
                let _ = self
                    .send_html_with_markup(
                        chat_id,
                        "Proses pembuatan userbot dibatalkan.",
                        Some(json!({"remove_keyboard": true})),
                    )
                    .await;
                return true;
            }
            if t.eq_ignore_ascii_case("/resend") && matches!(state, ManualLoginState::AwaitOtp) {
                match self.auth_mgr.resend_phone_code(user_id).await {
                    Ok(outcome) => self.handle_manual_auth_step(chat_id, user_id, outcome, None).await,
                    Err(e) => {
                        let _ = self
                            .send_html(
                                chat_id,
                                &format!("Gagal mengirim ulang kode OTP: <code>{}</code>", escape_html(&e.to_string())),
                            )
                            .await;
                    }
                }
                return true;
            }
            // If user enters a different command, exit manual login cleanly so the command runs
            if t.starts_with('/') {
                self.manual_login_states.remove(&user_id);
                return false;
            }
        }

        match state {
            ManualLoginState::AwaitPhone { api_id, api_hash } => {
                let phone = msg
                    .pointer("/contact/phone_number")
                    .and_then(|v| v.as_str())
                    .or(text_opt)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if phone.is_empty() {
                    let _ = self
                        .send_html(chat_id, "Nomor telepon tidak valid. Silakan kirim nomor Anda atau ketik <code>/cancel</code>.")
                        .await;
                    return true;
                }

                let _ = self
                    .send_html_with_markup(
                        chat_id,
                        "<i>Mengirim kode verifikasi...</i>",
                        Some(json!({"remove_keyboard": true})),
                    )
                    .await;

                match self
                    .auth_mgr
                    .start_phone_login(user_id, api_id, &api_hash, &phone)
                    .await
                {
                    Ok(outcome) => {
                        self.handle_manual_auth_step(chat_id, user_id, outcome, None).await;
                    }
                    Err(e) => {
                        self.manual_login_states.remove(&user_id);
                        let _ = self
                            .send_html(
                                chat_id,
                                &format!(
                                    "Gagal mengirim kode OTP: <code>{}</code>\n\nSilakan ulangi perintah <code>/buatbot api_id api_hash</code>.",
                                    escape_html(&e.to_string())
                                ),
                            )
                            .await;
                    }
                }
                true
            }

            ManualLoginState::AwaitEmail => {
                let Some(email) = text_opt.filter(|s| s.contains('@')) else {
                    let _ = self
                        .send_html(chat_id, "Masukkan alamat email yang valid atau ketik <code>/cancel</code>.")
                        .await;
                    return true;
                };
                match self.auth_mgr.send_setup_email_code(user_id, email).await {
                    Ok(outcome) => {
                        self.handle_manual_auth_step(chat_id, user_id, outcome, None).await;
                    }
                    Err(e) => {
                        let _ = self
                            .send_html(
                                chat_id,
                                &format!("Gagal mengirim kode email: <code>{}</code>", escape_html(&e.to_string())),
                            )
                            .await;
                    }
                }
                true
            }

            ManualLoginState::AwaitEmailCode => {
                let Some(code) = text_opt.filter(|s| !s.is_empty()) else {
                    let _ = self.send_html(chat_id, "Masukkan kode verifikasi dari email Anda.").await;
                    return true;
                };
                match self.auth_mgr.verify_setup_email_code(user_id, code).await {
                    Ok(outcome) => {
                        self.handle_manual_auth_step(chat_id, user_id, outcome, None).await;
                    }
                    Err(e) => {
                        let _ = self
                            .send_html(
                                chat_id,
                                &format!("Verifikasi email gagal: <code>{}</code>", escape_html(&e.to_string())),
                            )
                            .await;
                    }
                }
                true
            }

            ManualLoginState::AwaitOtp => {
                let Some(code) = text_opt.filter(|s| !s.is_empty()) else {
                    let _ = self.send_html(chat_id, "Masukkan kode OTP yang diterima (contoh: <code>1 2 3 4 5</code>).").await;
                    return true;
                };
                match self.auth_mgr.verify_otp_code(user_id, code).await {
                    Ok((outcome, completed)) => {
                        self.handle_manual_auth_step(chat_id, user_id, outcome, completed)
                            .await;
                    }
                    Err(e) => {
                        let _ = self
                            .send_html(
                                chat_id,
                                &format!(
                                    "Verifikasi OTP gagal: <code>{}</code>\n\nKirim ulang kode yang benar, ketik <code>/resend</code> untuk kirim ulang kode, atau <code>/cancel</code> untuk batal.",
                                    escape_html(&e.to_string())
                                ),
                            )
                            .await;
                    }
                }
                true
            }

            ManualLoginState::AwaitPassword => {
                let Some(password) = text_opt.filter(|s| !s.is_empty()) else {
                    let _ = self.send_html(chat_id, "Masukkan kata sandi verifikasi dua langkah (2FA) Anda.").await;
                    return true;
                };
                match self.auth_mgr.verify_2fa_password(user_id, password).await {
                    Ok((outcome, completed)) => {
                        self.handle_manual_auth_step(chat_id, user_id, outcome, Some(completed))
                            .await;
                    }
                    Err(e) => {
                        warn!(user_id, error = %e, "Manual 2FA verification failed");
                        let _ = self
                            .send_html(
                                chat_id,
                                &format!(
                                    "Verifikasi 2FA gagal: <code>{}</code>\n\nSilakan coba kirim kata sandi lagi atau ketik <code>/cancel</code>.",
                                    escape_html(&e.to_string())
                                ),
                            )
                            .await;
                    }
                }
                true
            }
        }
    }

    async fn handle_manual_auth_step(
        &self,
        chat_id: i64,
        user_id: i64,
        outcome: AuthStepOutcome,
        completed: Option<CompletedAuth>,
    ) {
        if let Some(done) = completed {
            self.manual_login_states.remove(&user_id);
            if !self.config.is_admin(user_id) && done.user_id != user_id {
                let _ = self
                    .send_html(
                        chat_id,
                        "Akun Telegram yang di-login tidak cocok dengan akun yang membuka bot. Harap login menggunakan akun Anda sendiri.",
                    )
                    .await;
                return;
            }
            if let Err(e) = self
                .db
                .add_ubot(
                    done.user_id,
                    done.api_id,
                    &done.api_hash,
                    &done.session_string,
                    Some(&done.grammers_snapshot_b64),
                )
                .await
            {
                let _ = self
                    .send_html(
                        chat_id,
                        &format!("Gagal menyimpan sesi: <code>{}</code>", escape_html(&e.to_string())),
                    )
                    .await;
                return;
            }
            let rec = UserbotRecord {
                user_id: done.user_id,
                api_id: done.api_id,
                api_hash: done.api_hash,
                session_string: done.session_string,
                grammers_session: Some(done.grammers_snapshot_b64),
            };
            match self.clients.hot_add_client(rec).await {
                Ok(_) => {
                    let _ = self.db.remove_prem(done.user_id).await;
                    let _ = self.db.remove_revoked(done.user_id).await;
                    let prefs = self.clients.get_prefixes(done.user_id);
                    let raw_pfx = prefs
                        .iter()
                        .find(|p| !p.is_empty() && !p.eq_ignore_ascii_case("none"))
                        .map(|s| s.as_str())
                        .unwrap_or(if prefs.iter().any(|p| p.is_empty() || p.eq_ignore_ascii_case("none")) {
                            ""
                        } else {
                            "!"
                        });
                    let pfx = escape_html(raw_pfx);
                    let _ = self
                        .send_html(
                            chat_id,
                            &format!(
                                "<b>Userbot berhasil diaktifkan.</b>\nKetik <code>{pfx}ping</code> atau <code>{pfx}help</code> untuk mulai menggunakan."
                            ),
                        )
                        .await;
                }
                Err(e) => {
                    let _ = self
                        .send_html(
                            chat_id,
                            &format!("Gagal mengaktifkan userbot: <code>{}</code>", escape_html(&e.to_string())),
                        )
                        .await;
                }
            }
            return;
        }

        match outcome {
            AuthStepOutcome::CodeSent {
                delivery: SentCodeDelivery::SetupEmailRequired { .. },
                instruction_id,
                ..
            } => {
                self.manual_login_states
                    .insert(user_id, (ManualLoginState::AwaitEmail, Instant::now()));
                let _ = self
                    .send_html(
                        chat_id,
                        &format!(
                            "{instruction_id}\n\nKirim alamat email aktif Anda untuk melanjutkan, atau ketik <code>/cancel</code>."
                        ),
                    )
                    .await;
            }
            AuthStepOutcome::CodeSent {
                can_resend,
                instruction_id,
                ..
            } => {
                self.manual_login_states
                    .insert(user_id, (ManualLoginState::AwaitOtp, Instant::now()));
                let resend_note = if can_resend {
                    "\nJika kode belum masuk, ketik <code>/resend</code> untuk mengirim ulang."
                } else {
                    ""
                };
                let _ = self
                    .send_html(
                        chat_id,
                        &format!(
                            "{instruction_id}\n\nSilakan kirim kode OTP dengan spasi antar angka (contoh: <code>1 2 3 4 5</code>).{resend_note}\nKetik <code>/cancel</code> untuk batal."
                        ),
                    )
                    .await;
            }
            AuthStepOutcome::SetupEmailSent { email_pattern, .. } => {
                self.manual_login_states
                    .insert(user_id, (ManualLoginState::AwaitEmailCode, Instant::now()));
                let _ = self
                    .send_html(
                        chat_id,
                        &format!(
                            "Kode verifikasi email telah dikirim ke <code>{}</code>.\nSilakan kirim kode verifikasi tersebut, atau ketik <code>/cancel</code>.",
                            escape_html(&email_pattern)
                        ),
                    )
                    .await;
            }
            AuthStepOutcome::PasswordRequired { hint } => {
                self.manual_login_states
                    .insert(user_id, (ManualLoginState::AwaitPassword, Instant::now()));
                let hint_line = hint
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|h| format!("\nPetunjuk: <code>{}</code>", escape_html(h)))
                    .unwrap_or_default();
                let _ = self
                    .send_html(
                        chat_id,
                        &format!(
                            "Akun ini mengaktifkan verifikasi dua langkah (2FA).{hint_line}\n\nSilakan kirim kata sandi 2FA Anda, atau ketik <code>/cancel</code>."
                        ),
                    )
                    .await;
            }
            AuthStepOutcome::Authorized { .. } => {
                self.manual_login_states.remove(&user_id);
                let _ = self
                    .send_html(chat_id, "Login berhasil. Silakan cek status melalui <code>/control</code>.")
                    .await;
            }
            AuthStepOutcome::QrPending { .. } => {}
        }
    }
}
