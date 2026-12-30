//! Status bar item state helpers (`winc/setStatus` id and error labels).

use tokio::time::Instant;

use crate::i18n::UiLocale;

pub const STATUS_ID: &str = "winc-complete";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Auth,
    RateLimit,
    NoBalance,
    Api,
    Network,
}

impl ErrorKind {
    pub fn label(self, locale: UiLocale) -> &'static str {
        match (self, locale) {
            (Self::Auth, UiLocale::En) => "Auth Error",
            (Self::Auth, UiLocale::Zh) => "鉴权失败",
            (Self::RateLimit, UiLocale::En) => "Rate Limit",
            (Self::RateLimit, UiLocale::Zh) => "触发限流",
            (Self::NoBalance, UiLocale::En) => "No Balance",
            (Self::NoBalance, UiLocale::Zh) => "余额不足",
            (Self::Api, UiLocale::En) => "API Error",
            (Self::Api, UiLocale::Zh) => "API 错误",
            (Self::Network, UiLocale::En) => "Network Error",
            (Self::Network, UiLocale::Zh) => "网络错误",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ErrorState {
    pub kind: ErrorKind,
    /// Hover detail (server message or reason).
    pub detail: String,
    /// `None` means blocked until reset (auth / no balance); `Some(t)` is a transient cooldown.
    pub retry_at: Option<Instant>,
}

impl ErrorState {
    pub fn is_active(&self, now: Instant) -> bool {
        match self.retry_at {
            Some(t) => now < t,
            None => true,
        }
    }
}
