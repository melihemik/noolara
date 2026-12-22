//! Handing mails to a server.

use super::message::Message;
use crate::config::SmtpConfig;
use crate::error::{Error, Result};

#[cfg(feature = "smtp")]
pub(super) use with_lettre::Smtp;

#[cfg(feature = "smtp")]
mod with_lettre {
    use super::*;
    use crate::config::SmtpSecurity;
    use crate::mailer::address::Address;
    use lettre::address::Envelope;
    use lettre::transport::smtp::authentication::Credentials;
    use lettre::transport::smtp::extension::ClientId;
    use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
    use std::collections::HashSet;
    use std::time::Duration;

    /// Keeps connections open for a while, for the next mails.
    pub(in crate::mailer) struct Smtp(AsyncSmtpTransport<Tokio1Executor>);

    impl Smtp {
        pub fn new(settings: &SmtpConfig) -> Result<Smtp> {
            type Transport = AsyncSmtpTransport<Tokio1Executor>;
            let host = settings.host.as_str();
            let transport = match settings.security {
                SmtpSecurity::Starttls => Transport::starttls_relay(host),
                SmtpSecurity::Tls => Transport::relay(host),
                SmtpSecurity::None => Ok(Transport::builder_dangerous(host)),
            };
            let transport = transport.map_err(|e| Error::Config(format!("mailer.smtp: {e}")))?;
            let mut transport = transport.port(settings.port).timeout(Some(Duration::from_secs(settings.timeout.max(1))));
            if let (Some(name), Some(password)) = (&settings.username, &settings.password) {
                transport = transport.credentials(Credentials::new(name.clone(), password.clone()));
            }
            if let Some(domain) = &settings.domain {
                transport = transport.hello_name(ClientId::Domain(domain.clone()));
            }
            Ok(Smtp(transport.build()))
        }

        pub async fn send(&self, message: &Message) -> Result<()> {
            let refused = |address: &Address, why: String| Error::Undeliverable(format!("{}: {why}", address.mailbox()));
            let address =
                |address: &Address| lettre::Address::new(address.local(), address.domain()).map_err(|e| refused(address, e.to_string()));
            let mut known = HashSet::new();
            let recipients = message.recipients.iter().filter(|recipient| known.insert(recipient.mailbox()));
            let recipients = recipients.map(address).collect::<Result<Vec<_>>>()?;
            let envelope = Envelope::new(Some(address(&message.sender)?), recipients).map_err(|e| Error::Undeliverable(e.to_string()))?;
            let sent = self.0.send_raw(&envelope, message.text.as_bytes()).await;
            sent.map(|_| ()).map_err(|e| {
                // If the server doesn't know us, the mail isn't at fault, and there is hope.
                let is_login = e.status().is_some_and(|code| ["530", "534", "535", "538"].contains(&code.to_string().as_str()));
                if e.is_permanent() && !is_login {
                    Error::Undeliverable(describe(&e))
                } else {
                    Error::msg(format!("SMTP: {}", describe(&e)))
                }
            })
        }
    }

    /// The error with its causes.
    fn describe(error: &dyn std::error::Error) -> String {
        let mut text = error.to_string();
        let mut source = error.source();
        while let Some(cause) = source {
            let cause_text = cause.to_string();
            if !text.contains(&cause_text) {
                text.push_str(&format!(": {cause_text}"));
            }
            source = cause.source();
        }
        text
    }
}

#[cfg(not(feature = "smtp"))]
pub(super) struct Smtp;

#[cfg(not(feature = "smtp"))]
impl Smtp {
    pub fn new(_settings: &SmtpConfig) -> Result<Smtp> {
        let problem = "mailer.delivery_method = \"smtp\" needs the feature `smtp` of noolara: features = [\"smtp\"] in Cargo.toml";
        Err(Error::Config(problem.into()))
    }

    pub async fn send(&self, _message: &Message) -> Result<()> {
        unreachable!("there is no such connection")
    }
}
