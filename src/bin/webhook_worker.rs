use aes_gcm::{aead::{Aead, KeyInit}, Aes256Gcm, Nonce};
use hmac::{Hmac, Mac};
use reqwest::{header, redirect::Policy, Client};
use serde_json::Value;
use sha2::Sha256;
use sqlx::{postgres::PgPoolOptions, FromRow, PgPool};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use tokio::{net::lookup_host, time::sleep};
use url::Url;
use uuid::Uuid;

const MAX_ATTEMPTS: i32 = 8;

#[derive(Debug, FromRow)]
struct DeliveryJob {
    id: Uuid,
    url: String,
    secret_ciphertext: Vec<u8>,
    payload: Value,
    event_type: String,
    attempts: i32,
}

fn encryption_key() -> Result<Vec<u8>, String> {
    let encoded = std::env::var("WEBHOOK_ENCRYPTION_KEY")
        .map_err(|_| "WEBHOOK_ENCRYPTION_KEY is required".to_string())?;
    let key = hex::decode(encoded)
        .map_err(|_| "WEBHOOK_ENCRYPTION_KEY must be 64 hexadecimal characters".to_string())?;
    if key.len() != 32 {
        return Err("WEBHOOK_ENCRYPTION_KEY must decode to 32 bytes".into());
    }
    Ok(key)
}

fn decrypt_secret(ciphertext: &[u8], key: &[u8]) -> Result<String, String> {
    const NONCE_LENGTH: usize = 12;
    const AUTH_TAG_LENGTH: usize = 16;
    if key.len() != 32 || ciphertext.len() < NONCE_LENGTH + AUTH_TAG_LENGTH {
        return Err("stored webhook secret or encryption key is invalid".into());
    }
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| "invalid encryption key".to_string())?;
    let plaintext = cipher.decrypt(Nonce::from_slice(&ciphertext[..NONCE_LENGTH]), &ciphertext[NONCE_LENGTH..])
        .map_err(|_| "could not decrypt webhook secret".to_string())?;
    String::from_utf8(plaintext).map_err(|_| "webhook secret is not valid UTF-8".into())
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            !(v.is_private() || v.is_loopback() || v.is_link_local() || v.is_unspecified()
                || v.is_broadcast() || v.is_multicast()
                || o[0] == 0 || o[0] >= 240
                || (o[0] == 100 && (64..=127).contains(&o[1]))
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 192 && o[1] == 0 && o[2] == 2)
                || (o[0] == 192 && o[1] == 88 && o[2] == 99)
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
                || (o[0] == 198 && o[1] == 51 && o[2] == 100)
                || (o[0] == 203 && o[1] == 0 && o[2] == 113))
        }
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return public_ip(IpAddr::V4(v4));
            }
            let segments = v.segments();
            (segments[0] & 0xe000) == 0x2000
                && !(segments[0] == 0x2001 && (segments[1] <= 0x01ff || segments[1] == 0x0db8))
                && segments[0] != 0x2002
                && !(segments[0] == 0x3fff && segments[1] <= 0x0fff)
        }
    }
}

async fn pinned_client(raw_url: &str) -> Result<(Client, Url), String> {
    let url = Url::parse(raw_url).map_err(|_| "invalid webhook URL".to_string())?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some()
        || url.fragment().is_some() {
        return Err("webhook destination must be a clean HTTPS URL".into());
    }
    let host = url.host_str().ok_or_else(|| "webhook host is missing".to_string())?
        .trim_matches(['[', ']']).to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local")
        || host == "metadata" || host == "metadata.google.internal" {
        return Err("webhook host is not publicly routable".into());
    }
    let port = url.port_or_known_default().ok_or_else(|| "webhook port is invalid".to_string())?;
    let addresses: Vec<SocketAddr> = if let Ok(ip) = host.parse::<IpAddr>() {
        vec![SocketAddr::new(ip, port)]
    } else {
        lookup_host((host.as_str(), port)).await
            .map_err(|_| "could not resolve webhook destination".to_string())?.collect()
    };
    if addresses.is_empty() || addresses.iter().any(|addr| !public_ip(addr.ip())) {
        return Err("webhook destination resolves to a non-public IP address".into());
    }
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(10))
        .resolve_to_addrs(&host, &addresses)
        .build()
        .map_err(|_| "could not initialise secure HTTP client".to_string())?;
    Ok((client, url))
}

fn signature(secret: &str, timestamp: i64, body: &str) -> Result<String, String> {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes())
        .map_err(|_| "invalid webhook signing key".to_string())?;
    mac.update(format!("{timestamp}.{body}").as_bytes());
    Ok(format!("t={timestamp},v1={}", hex::encode(mac.finalize().into_bytes())))
}

async fn claim_batch(pool: &PgPool) -> Result<Vec<DeliveryJob>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let jobs = sqlx::query_as::<_, DeliveryJob>(
        "select d.id, d.organization_id, d.endpoint_id, d.event_id, e.url, e.secret_ciphertext, \
         ev.payload, ev.event_type, d.attempts \
         from webhook_deliveries d \
         join webhook_endpoints e on e.id = d.endpoint_id and e.organization_id = d.organization_id \
         join webhook_events ev on ev.id = d.event_id and ev.organization_id = d.organization_id \
         where e.enabled = true and ((d.status in ('pending','retrying') and d.next_attempt_at <= now()) \
         or (d.status = 'delivering' and d.locked_at < now() - interval '5 minutes')) \
         order by d.next_attempt_at, d.created_at limit 10 for update of d skip locked"
    ).fetch_all(&mut *tx).await?;

    for job in &jobs {
        sqlx::query("update webhook_deliveries set status = 'delivering', attempts = attempts + 1, locked_at = now(), updated_at = now() where id = $1")
            .bind(job.id).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(jobs)
}

async fn record_result(
    pool: &PgPool,
    job: &DeliveryJob,
    delivered: bool,
    http_status: Option<i32>,
    error: Option<String>,
) -> Result<(), sqlx::Error> {
    let attempt = job.attempts + 1;
    let status = if delivered { "delivered" } else if attempt >= MAX_ATTEMPTS { "failed" } else { "retrying" };
    let delay = std::cmp::min(3600_i32, 5_i32.saturating_mul(1_i32 << attempt.min(9)));
    let error = error.map(|v| v.chars().take(500).collect::<String>());
    sqlx::query(
        "update webhook_deliveries set status = $2, last_http_status = $3, last_error = $4, \
         delivered_at = case when $2 = 'delivered' then now() else null end, \
         next_attempt_at = case when $2 = 'retrying' then now() + ($5 * interval '1 second') else next_attempt_at end, \
         locked_at = null, updated_at = now() where id = $1"
    )
    .bind(job.id).bind(status).bind(http_status).bind(error).bind(delay)
    .execute(pool).await?;
    Ok(())
}

async fn deliver(pool: &PgPool, job: DeliveryJob, key: &[u8]) {
    let result: Result<(i32, bool), String> = async {
        let secret = decrypt_secret(&job.secret_ciphertext, key)?;
        let (client, url) = pinned_client(&job.url).await?;
        let body = job.payload.to_string();
        if body.len() > 256 * 1024 {
            return Err("webhook payload exceeds the 256 KiB limit".into());
        }
        let timestamp = chrono_free_unix_time();
        let signed = signature(&secret, timestamp, &body)?;
        let response = client.post(url)
            .header(header::CONTENT_TYPE, "application/json")
            .header("PayNexa-Event", &job.event_type)
            .header("PayNexa-Delivery", job.id.to_string())
            .header("PayNexa-Timestamp", timestamp.to_string())
            .header("PayNexa-Signature", signed)
            .body(body)
            .send().await.map_err(|_| "webhook request failed or timed out".to_string())?;
        let status = response.status().as_u16() as i32;
        Ok((status, (200..300).contains(&status)))
    }.await;

    match result {
        Ok((status, true)) => {
            if let Err(e) = record_result(pool, &job, true, Some(status), None).await {
                eprintln!("could not record webhook delivery result: {e}");
            }
        }
        Ok((status, false)) => {
            if let Err(e) = record_result(pool, &job, false, Some(status), Some(format!("destination returned HTTP {status}"))).await {
                eprintln!("could not record webhook retry: {e}");
            }
        }
        Err(error) => {
            if let Err(e) = record_result(pool, &job, false, None, Some(error)).await {
                eprintln!("could not record webhook failure: {e}");
            }
        }
    }
}

fn chrono_free_unix_time() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default().as_secs() as i64
}

#[tokio::main]
async fn main() {
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL is required");
    let key = encryption_key().expect("valid WEBHOOK_ENCRYPTION_KEY is required");
    let pool = PgPoolOptions::new().max_connections(5).connect(&database_url).await
        .expect("could not connect to PostgreSQL");
    sqlx::migrate!().run(&pool).await.expect("could not apply migrations");
    eprintln!("PayNexa webhook worker started");

    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("could not register SIGTERM handler");
    loop {
        #[cfg(unix)]
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = terminate.recv() => break,
            _ = sleep(Duration::from_secs(2)) => {}
        }
        #[cfg(not(unix))]
        sleep(Duration::from_secs(2)).await;

        match claim_batch(&pool).await {
            Ok(jobs) => {
                for job in jobs {
                    deliver(&pool, job, &key).await;
                }
            }
            Err(error) => eprintln!("webhook queue poll failed: {error}"),
        }
    }
    eprintln!("PayNexa webhook worker stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_ip_filter_rejects_private_and_reserved_ranges() {
        assert!(public_ip("8.8.8.8".parse().unwrap()));
        assert!(public_ip("2606:4700:4700::1111".parse().unwrap()));
        for address in ["127.0.0.1", "10.0.0.1", "172.16.0.1", "192.168.1.1",
            "169.254.169.254", "100.64.0.1", "192.0.2.1", "198.51.100.1",
            "203.0.113.1", "224.0.0.1", "240.0.0.1", "::1",
            "fc00::1", "fe80::1", "2001:db8::1", "2001:1::1", "2002:0808:0808::1", "3fff::1",
            "::ffff:127.0.0.1", "::ffff:10.0.0.1", "::ffff:169.254.169.254",
            "2001:20::1", "2001:db8:1::1"] {
            assert!(!public_ip(address.parse().unwrap()), "unexpectedly allowed {address}");
        }
    }

    #[test]
    fn public_ip_filter_allows_mapped_public_ipv4_but_not_mapped_private_ipv4() {
        assert!(public_ip("::ffff:8.8.8.8".parse().unwrap()));
        assert!(public_ip("::ffff:1.1.1.1".parse().unwrap()));
        for address in ["::ffff:127.0.0.1", "::ffff:10.1.2.3", "::ffff:169.254.169.254"] {
            assert!(!public_ip(address.parse().unwrap()), "mapped private address was allowed: {address}");
        }
    }

    #[test]
    fn webhook_secret_decryption_rejects_truncated_or_tampered_ciphertext() {
        let key = [11_u8; 32];
        let cipher = Aes256Gcm::new_from_slice(&key).unwrap();
        let nonce = [9_u8; 12];
        let encrypted = cipher.encrypt(Nonce::from_slice(&nonce), b"webhook-test-secret".as_slice()).unwrap();
        let mut stored = nonce.to_vec();
        stored.extend(encrypted);
        assert_eq!(decrypt_secret(&stored, &key).unwrap(), "webhook-test-secret");

        let mut tampered = stored.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert!(decrypt_secret(&tampered, &key).is_err());
        assert!(decrypt_secret(&stored[..20], &key).is_err());
        assert!(decrypt_secret(&stored, &[3_u8; 16]).is_err());
    }

    #[test]
    fn webhook_signature_is_timestamped_and_versioned() {
        let first = signature("test-secret", 1_800_000_000, r#"{"type":"payment.succeeded"}"#).unwrap();
        let same = signature("test-secret", 1_800_000_000, r#"{"type":"payment.succeeded"}"#).unwrap();
        let other_timestamp = signature("test-secret", 1_800_000_001, r#"{"type":"payment.succeeded"}"#).unwrap();
        assert_eq!(first, same);
        assert!(first.starts_with("t=1800000000,v1="));
        assert_ne!(first, other_timestamp);
    }
}
