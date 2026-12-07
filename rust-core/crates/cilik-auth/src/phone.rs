use anyhow::{anyhow, Result};
use grammers_tl_types as tl;
use serde::{Deserialize, Serialize};

/// Structured representation of Telegram's `auth.SentCodeType`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SentCodeDelivery {
    App {
        length: i32,
    },
    Sms {
        length: i32,
    },
    Call {
        length: i32,
    },
    FlashCall {
        pattern: String,
    },
    MissedCall {
        prefix: String,
        length: i32,
    },
    EmailCode {
        email_pattern: String,
        length: i32,
        reset_available_period: Option<i32>,
    },
    SetupEmailRequired {
        apple_signin_allowed: bool,
        google_signin_allowed: bool,
    },
    FragmentSms {
        url: String,
        length: i32,
    },
    Other {
        description: String,
    },
}

impl SentCodeDelivery {
    pub fn from_tl(sent_type: &tl::enums::auth::SentCodeType) -> Self {
        match sent_type {
            tl::enums::auth::SentCodeType::App(x) => Self::App { length: x.length },
            tl::enums::auth::SentCodeType::Sms(x) => Self::Sms { length: x.length },
            tl::enums::auth::SentCodeType::Call(x) => Self::Call { length: x.length },
            tl::enums::auth::SentCodeType::FlashCall(x) => Self::FlashCall {
                pattern: x.pattern.clone(),
            },
            tl::enums::auth::SentCodeType::MissedCall(x) => Self::MissedCall {
                prefix: x.prefix.clone(),
                length: x.length,
            },
            tl::enums::auth::SentCodeType::EmailCode(x) => Self::EmailCode {
                email_pattern: x.email_pattern.clone(),
                length: x.length,
                reset_available_period: x.reset_available_period,
            },
            tl::enums::auth::SentCodeType::SetUpEmailRequired(x) => Self::SetupEmailRequired {
                apple_signin_allowed: x.apple_signin_allowed,
                google_signin_allowed: x.google_signin_allowed,
            },
            tl::enums::auth::SentCodeType::FragmentSms(x) => Self::FragmentSms {
                url: x.url.clone(),
                length: x.length,
            },
            other => Self::Other {
                description: format!("{other:?}"),
            },
        }
    }

    /// Clear, accurate Indonesian guidance (safe HTML) so users know EXACTLY where to look for their OTP.
    pub fn indonesian_instruction(&self) -> String {
        fn esc(s: &str) -> String {
            s.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        }
        match self {
            Self::App { length } => format!(
                "📱 Kode OTP ({length} digit) telah dikirim ke <b>aplikasi Telegram</b> Anda (chat resmi Telegram). Jika tidak masuk, tekan tombol <b>Kirim Ulang OTP</b> setelah hitung mundur selesai."
            ),
            Self::Sms { length } => format!(
                "💬 Kode OTP ({length} digit) telah dikirim melalui <b>SMS</b> ke nomor Anda."
            ),
            Self::Call { length } => format!(
                "📞 Telegram sedang <b>menelepon</b> nomor Anda untuk membacakan kode OTP ({length} digit)."
            ),
            Self::EmailCode {
                email_pattern,
                length,
                ..
            } => format!(
                "✉️ Kode OTP ({length} digit) telah dikirim ke <b>Email</b>: <code>{}</code>.\nSilakan cek Inbox / Spam email tersebut lalu masukkan kodenya di sini.",
                esc(email_pattern)
            ),
            Self::SetupEmailRequired { .. } => {
                "⚠️ Telegram meminta Anda <b>menghubungkan email login</b> terlebih dahulu.\nMasukkan alamat email aktif Anda di form ini untuk menerima kode verifikasi email, atau gunakan <b>Login via QR Code</b> agar langsung masuk tanpa OTP!".to_string()
            }
            Self::FragmentSms { url, length } => format!(
                "🔐 Kode OTP ({length} digit) dikirim melalui <b>Fragment</b> ({}).",
                esc(url)
            ),
            Self::FlashCall { .. } | Self::MissedCall { .. } => {
                "📞 Telegram mengirimkan panggilan verifikasi (Missed/Flash Call). Masukkan digit terakhir sesuai instruksi.".to_string()
            }
            Self::Other { description } => format!(
                "ℹ️ Kode OTP dikirim melalui metode: <code>{}</code>.",
                esc(description)
            ),
        }
    }
}

/// Normalize Indonesian & international phone numbers cleanly:
/// - `0812-3456-7890` -> `+6281234567890`
/// - `62 812 3456 7890` -> `+6281234567890`
/// - `+1 (555) 123-4567` -> `+15551234567`
pub fn normalize_phone_number(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("Nomor telepon tidak boleh kosong."));
    }

    let has_plus = trimmed.starts_with('+');
    let digits: String = trimmed.chars().filter(|c| c.is_ascii_digit()).collect();

    if digits.len() < 8 || digits.len() > 15 {
        return Err(anyhow!(
            "Panjang nomor telepon tidak valid ({} digit). Gunakan format internasional seperti +62812xxxx.",
            digits.len()
        ));
    }

    if has_plus {
        Ok(format!("+{digits}"))
    } else if let Some(rest) = digits.strip_prefix('0') {
        // Default local Indonesian numbers `08...` -> `+628...`
        Ok(format!("+62{rest}"))
    } else {
        Ok(format!("+{digits}"))
    }
}

/// Strip spaces, dashes, and invisible characters from user OTP input.
pub fn sanitize_otp_code(raw: &str) -> Result<String> {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() < 4 || digits.len() > 8 {
        return Err(anyhow!(
            "Format kode OTP tidak valid ({} digit).",
            digits.len()
        ));
    }
    Ok(digits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_indonesian_and_international_numbers() {
        assert_eq!(
            normalize_phone_number("0812-3456-7890").unwrap(),
            "+6281234567890"
        );
        assert_eq!(
            normalize_phone_number("62 812 3456 7890").unwrap(),
            "+6281234567890"
        );
        assert_eq!(
            normalize_phone_number("+6281234567890").unwrap(),
            "+6281234567890"
        );
        assert_eq!(
            normalize_phone_number("+1 (555) 123-4567").unwrap(),
            "+15551234567"
        );
    }

    #[test]
    fn rejects_invalid_phone_numbers() {
        assert!(normalize_phone_number("").is_err());
        assert!(normalize_phone_number("12345").is_err());
    }

    #[test]
    fn sanitizes_spaced_and_dashed_otp_codes() {
        assert_eq!(sanitize_otp_code("1 2 3 4 5").unwrap(), "12345");
        assert_eq!(sanitize_otp_code("123-456").unwrap(), "123456");
        assert!(sanitize_otp_code("12").is_err());
    }
}
