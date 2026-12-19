//! PayNexa core: multi-tenant payment orchestration and reconciliation.
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post},
    Json, Router,
};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use aes_gcm::{aead::{Aead, KeyInit}, Aes256Gcm, Nonce};
use std::net::IpAddr;
use url::Url;
use sqlx::{postgres::PgPoolOptions, PgPool};
use tower_http::cors::CorsLayer;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone)]
struct App {
    store: Arc<Mutex<Store>>,
    db: Option<PgPool>,
}
type Out = Result<(StatusCode, Json<Value>), ApiErr>;

#[derive(Debug)]
struct ApiErr(StatusCode, String);
impl IntoResponse for ApiErr {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}
fn bad(m: &str) -> ApiErr {
    ApiErr(StatusCode::BAD_REQUEST, m.into())
}
fn ok<T: Serialize>(code: StatusCode, v: T) -> Out {
    Ok((code, Json(serde_json::to_value(v).unwrap())))
}

// ---------- Provider adapters ----------
trait Adapter: Send + Sync {
    fn id(&self) -> &'static str;
    fn charge(&self, amount: i64, phone: Option<&str>) -> Result<String, String>;
}
struct MPesa;
struct Airtel;
struct Card;
fn tx(prefix: &str) -> String {
    format!("{prefix}{}", uuid::Uuid::new_v4().simple().to_string()[..8].to_uppercase())
}
// Sandbox behaviour: M-Pesa declines phones ending 99, Airtel ending 77, cards decline above 1,000,000.
impl Adapter for MPesa {
    fn id(&self) -> &'static str { "mpesa" }
    fn charge(&self, _a: i64, p: Option<&str>) -> Result<String, String> {
        let p = p.ok_or("phone number required")?;
        if p.ends_with("99") { return Err("customer declined STK push".into()); }
        Ok(tx("MP"))
    }
}
impl Adapter for Airtel {
    fn id(&self) -> &'static str { "airtel" }
    fn charge(&self, _a: i64, p: Option<&str>) -> Result<String, String> {
        let p = p.ok_or("phone number required")?;
        if p.ends_with("77") { return Err("insufficient funds".into()); }
        Ok(tx("AM"))
    }
}
impl Adapter for Card {
    fn id(&self) -> &'static str { "card" }
    fn charge(&self, a: i64, _p: Option<&str>) -> Result<String, String> {
        if a > 1_000_000 { return Err("amount exceeds card limit".into()); }
        Ok(tx("CD"))
    }
}
fn adapters() -> Vec<Box<dyn Adapter>> {
    vec![Box::new(MPesa), Box::new(Airtel), Box::new(Card)]
}

// ---------- Domain ----------
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
enum Recon { Pending, Matched, Partial, Overpaid, Unmatched, Exception }
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
enum InvStatus { Open, PartiallyPaid, Paid, Overpaid }

#[derive(Clone, Serialize, Deserialize)]
struct Attempt { provider: String, ok: bool, message: String }
type ReconciliationRow = (String, String, i64, String, String, i64, i64, String);
type SettlementPaymentMatch = (String, i64, String, String);
type SettlementReprocessRow = (uuid::Uuid, String, String, i64, String);

#[derive(Clone, Serialize, Deserialize)]
struct Payment {
    id: String,
    #[serde(skip)]
    org: String,
    amount: i64,
    currency: String,
    reference: Option<String>,
    provider: Option<String>,
    status: String,
    attempts: Vec<Attempt>,
    reconciliation: Recon,
    invoice: Option<String>,
    created_at: u64,
}
fn unknown_provider_metadata(payment: &Payment) -> (Option<String>, Option<String>, i32) {
    let provider = payment.provider.clone().or_else(|| {
        payment.attempts.last().map(|attempt| attempt.provider.clone())
    });
    let provider_reference = payment.attempts.iter().rev()
        .find(|attempt| attempt.ok)
        .map(|attempt| attempt.message.clone());
    let attempt_count = i32::try_from(payment.attempts.len()).unwrap_or(i32::MAX);
    (provider, provider_reference, attempt_count)
}

#[derive(Clone, Serialize, Deserialize)]
struct Invoice {
    id: String,
    #[serde(skip)]
    org: String,
    reference: String,
    customer: String,
    amount: i64,
    paid: i64,
    status: InvStatus,
}
#[derive(Clone, Serialize, Deserialize)]
struct Event {
    id: String,
    #[serde(skip)]
    org: String,
    r#type: String,
    body: String,
    signature: String,
}
#[derive(Clone)]
struct Org { name: String, secret: String }

#[derive(Clone, Default)]
struct Store {
    orgs: HashMap<String, Org>,
    keys: HashMap<String, String>,
    payments: Vec<Payment>,
    invoices: Vec<Invoice>,
    events: Vec<Event>,
    health: HashMap<String, bool>,
    idem: HashMap<String, (String, String)>,
    dirty: Vec<(&'static str, String)>,
}
impl Store {
    fn touch(&mut self, kind: &'static str, id: String) { self.dirty.push((kind, id)); }
}

fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() }
fn hash(k: &str) -> String { hex::encode(Sha256::digest(k.as_bytes())) }
fn sign(secret: &str, body: &str) -> String {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes()).unwrap();
    m.update(body.as_bytes());
    hex::encode(m.finalize().into_bytes())
}
fn uid(p: &str) -> String { format!("{p}_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]) }

#[cfg(test)]
fn create_org(s: &mut Store, name: &str) -> (String, String, String) {
    let (id, key, secret) = (uid("org"), format!("nc_test_{}", uuid::Uuid::new_v4().simple()), format!("whsec_{}", uuid::Uuid::new_v4().simple()));
    s.keys.insert(hash(&key), id.clone());
    s.orgs.insert(id.clone(), Org { name: name.into(), secret: secret.clone() });
    s.touch("org", id.clone());
    s.touch("key", hash(&key));
    (id, key, secret)
}

fn emit(s: &mut Store, org: &str, kind: &str, data: Value) {
    let body = json!({ "type": kind, "created_at": now(), "data": data }).to_string();
    let signature = sign(&s.orgs[org].secret, &body);
    let eid = uid("evt");
    s.events.push(Event { id: eid.clone(), org: org.into(), r#type: kind.into(), body, signature });
    s.touch("event", eid);
}

// ---------- Orchestration ----------
fn route(ad: &[Box<dyn Adapter>], up: &HashMap<String, bool>, prefer: &[String], failover: bool, amount: i64, phone: Option<&str>) -> (Option<String>, Vec<Attempt>) {
    let mut order: Vec<&Box<dyn Adapter>> = vec![];
    for p in prefer {
        if let Some(a) = ad.iter().find(|a| a.id() == p) {
            if !order.iter().any(|o| o.id() == a.id()) { order.push(a); }
        }
    }
    if order.is_empty() || failover {
        for a in ad { if !order.iter().any(|o| o.id() == a.id()) { order.push(a); } }
    }
    if !failover { order.truncate(1); }
    let mut attempts = vec![];
    for a in order {
        if !up.get(a.id()).copied().unwrap_or(true) {
            attempts.push(Attempt { provider: a.id().into(), ok: false, message: "provider marked down".into() });
            continue;
        }
        match a.charge(amount, phone) {
            Ok(m) => {
                attempts.push(Attempt { provider: a.id().into(), ok: true, message: m });
                return (Some(a.id().into()), attempts);
            }
            Err(e) => attempts.push(Attempt { provider: a.id().into(), ok: false, message: e }),
        }
    }
    (None, attempts)
}

#[derive(Deserialize, Serialize)]
struct Routing {
    #[serde(default)]
    prefer: Vec<String>,
    #[serde(default = "yes")]
    failover: bool,
}
fn yes() -> bool { true }
impl Default for Routing {
    fn default() -> Self { Routing { prefer: vec![], failover: true } }
}
#[derive(Deserialize, Serialize)]
struct PayReq {
    amount: i64,
    #[serde(default = "kes")]
    currency: String,
    reference: Option<String>,
    phone: Option<String>,
    #[serde(default)]
    routing: Routing,
}
fn kes() -> String { "KES".into() }

fn pay(s: &mut Store, org: &str, r: PayReq, idem: Option<String>) -> Result<Payment, ApiErr> {
    if r.amount <= 0 { return Err(bad("amount must be positive")); }
    if r.currency != "KES" { return Err(bad("only KES is supported in v1")); }
    let request_hash = hex::encode(Sha256::digest(serde_json::to_vec(&r).unwrap()));
    let ik = idem.map(|k| format!("{org}:{k}"));
    if let Some((id, prior_hash)) = ik.as_ref().and_then(|k| s.idem.get(k)) {
        if !prior_hash.is_empty() && prior_hash != &request_hash {
            return Err(ApiErr(StatusCode::CONFLICT, "idempotency key was already used with a different request".into()));
        }
        if let Some(p) = s.payments.iter().find(|p| &p.id == id) { return Ok(p.clone()); }
    }
    let ad = adapters();
    let up: HashMap<String, bool> = ad.iter().map(|a| (a.id().to_string(), s.health.get(&format!("{org}:{}", a.id())).copied().unwrap_or(true))).collect();
    let (provider, attempts) = route(&ad, &up, &r.routing.prefer, r.routing.failover, r.amount, r.phone.as_deref());
    let status = if provider.is_some() { "succeeded" } else { "failed" };
    let p = Payment {
        id: uid("pay"), org: org.into(), amount: r.amount, currency: r.currency, reference: r.reference,
        provider, status: status.into(), attempts, reconciliation: Recon::Pending, invoice: None, created_at: now(),
    };
    s.payments.push(p.clone());
    let idx = s.payments.len() - 1;
    s.touch("payment", p.id.clone());
    if let Some(k) = ik { s.idem.insert(k.clone(), (p.id.clone(), request_hash)); s.touch("idem", k); }
    emit(s, org, &format!("payment.{status}"), json!({ "id": p.id, "provider": p.provider, "amount": p.amount }));
    if status == "succeeded" { reconcile(s, idx); }
    Ok(s.payments[idx].clone())
}

// ---------- Reconciliation ----------
fn reconcile(s: &mut Store, idx: usize) {
    let (org, reference, amt) = { let p = &s.payments[idx]; (p.org.clone(), p.reference.clone(), p.amount) };
    let inv = reference.and_then(|r| s.invoices.iter_mut().find(|i| i.org == org && i.reference == r));
    let mut inv_id: Option<String> = None;
    let p = &mut s.payments[idx];
    match inv {
        None => { p.reconciliation = Recon::Unmatched; p.invoice = None; }
        Some(i) => {
            inv_id = Some(i.id.clone());
            let due = i.amount - i.paid;
            p.invoice = Some(i.reference.clone());
            p.reconciliation = if amt == due { Recon::Matched } else if amt < due { Recon::Partial } else { Recon::Overpaid };
            i.paid += amt;
            i.status = if i.paid == i.amount { InvStatus::Paid } else if i.paid < i.amount { InvStatus::PartiallyPaid } else { InvStatus::Overpaid };
        }
    }
    let (id, rec, inv) = (p.id.clone(), p.reconciliation.clone(), p.invoice.clone());
    s.touch("payment", id.clone());
    if let Some(x) = inv_id { s.touch("invoice", x); }
    emit(s, &org, "payment.reconciled", json!({ "id": id, "reconciliation": rec, "invoice": inv }));
}

/// Re-check unmatched payments whose invoice was created after the payment arrived.
fn rerun(s: &mut Store, org: &str) -> usize {
    let todo: Vec<usize> = (0..s.payments.len())
        .filter(|&i| {
            let p = &s.payments[i];
            p.org == org && p.status == "succeeded" && p.reconciliation == Recon::Unmatched
                && p.reference.as_ref().is_some_and(|r| s.invoices.iter().any(|v| v.org == org && &v.reference == r))
        })
        .collect();
    for &i in &todo { reconcile(s, i); }
    todo.len()
}


// ---------- Persistence (write-through to PostgreSQL when DATABASE_URL is set) ----------
fn row(s: &Store, kind: &str, id: &str) -> Option<(String, Value)> {
    let org_of = |k: &str| k.split(':').next().unwrap_or_default().to_string();
    match kind {
        "org" => s.orgs.get(id).map(|o| (id.to_string(), json!({ "name": o.name }))),
        "key" => s.keys.get(id).map(|o| (o.clone(), json!({ "org": o }))),
        "payment" => s.payments.iter().find(|p| p.id == id).map(|p| (p.org.clone(), serde_json::to_value(p).unwrap())),
        "invoice" => s.invoices.iter().find(|i| i.id == id).map(|i| (i.org.clone(), serde_json::to_value(i).unwrap())),
        "event" => s.events.iter().find(|e| e.id == id).map(|e| (e.org.clone(), serde_json::to_value(e).unwrap())),
        "health" => s.health.get(id).map(|u| (org_of(id), json!({ "up": u }))),
        "idem" => s.idem.get(id).map(|(p, request_hash)| (org_of(id), json!({ "payment": p, "request_hash": request_hash }))),
        _ => None,
    }
}

impl App {
    fn lock(&self) -> MutexGuard<'_, Store> { self.store.lock().unwrap() }

    /// Write every object changed since the last flush in one transaction.
    async fn flush(&self) {
        let mut dirty = std::mem::take(&mut self.lock().dirty);
        dirty.sort();
        dirty.dedup();
        let Some(db) = &self.db else { return };
        let rows: Vec<(String, String, String, Value)> = {
            let s = self.lock();
            dirty.iter().filter_map(|(k, id)| row(&s, k, id).map(|(o, d)| (k.to_string(), id.clone(), o, d))).collect()
        };
        if rows.is_empty() { return; }
        let res: Result<(), sqlx::Error> = async {
            let mut tx = db.begin().await?;
            for (k, id, o, d) in rows {
                sqlx::query("insert into records (kind, id, org, doc) values ($1, $2, $3, $4) on conflict (kind, id) do update set doc = excluded.doc")
                    .bind(k).bind(id).bind(o).bind(d).execute(&mut *tx).await?;
            }
            tx.commit().await
        }.await;
        if let Err(e) = res {
            // Do not lose writes when PostgreSQL is temporarily unavailable.
            // Re-queue the changed records so the next request can retry them.
            eprintln!("persist failed; changes queued for retry: {e}");
            self.lock().dirty.extend(dirty);
        }
    }
}

async fn load(db: &PgPool) -> Result<Store, sqlx::Error> {
    // Load compatibility records first. They still contain prototype-only data
    // such as the webhook signing secret and provider health overrides.
    let rows: Vec<(String, String, String, Value)> =
        sqlx::query_as("select kind, id, org, doc from records order by seq")
            .fetch_all(db).await?;
    let mut s = Store::default();
    let text = |d: &Value, k: &str| d[k].as_str().unwrap_or_default().to_string();
    for (kind, id, org, doc) in rows {
        match kind.as_str() {
            "org" => { s.orgs.insert(id, Org { name: text(&doc, "name"), secret: text(&doc, "secret") }); }
            "key" => { s.keys.insert(id, text(&doc, "org")); }
            "payment" => { let mut p: Payment = serde_json::from_value(doc).unwrap(); p.org = org; s.payments.push(p); }
            "invoice" => { let mut i: Invoice = serde_json::from_value(doc).unwrap(); i.org = org; s.invoices.push(i); }
            "event" => { let mut e: Event = serde_json::from_value(doc).unwrap(); e.org = org; s.events.push(e); }
            "health" => { s.health.insert(id, doc["up"].as_bool().unwrap_or(true)); }
            "idem" => { s.idem.insert(id, (text(&doc, "payment"), text(&doc, "request_hash"))); }
            _ => {}
        }
    }

    // Move legacy organisation signing secrets out of JSONB and into the
    // encrypted typed column. If encryption is not configured yet, keep the
    // legacy value available in memory and retry the migration on next startup.
    let legacy_secrets: Vec<(String, String)> = s.orgs.iter()
        .filter(|(_, record)| !record.secret.is_empty())
        .map(|(id, record)| (id.clone(), record.secret.clone()))
        .collect();
    for (id, secret) in legacy_secrets {
        let existing: Option<Option<Vec<u8>>> = sqlx::query_scalar(
            "select event_secret_ciphertext from organizations where id = $1"
        ).bind(&id).fetch_optional(db).await?;
        if let Some(existing_ciphertext) = existing {
            if existing_ciphertext.is_none() {
                // Fail startup rather than silently continue with a plaintext
                // organisation secret when an existing tenant needs migration.
                let encrypted = encrypt_webhook_secret(&secret)
                    .map_err(|error| sqlx::Error::Decode(Box::new(std::io::Error::other(error.1))))?;
                sqlx::query("update organizations set event_secret_ciphertext = $2 where id = $1 and event_secret_ciphertext is null")
                    .bind(&id).bind(encrypted).execute(db).await?;
            }
            sqlx::query("update records set doc = doc - 'secret' where kind = 'org' and id = $1")
                .bind(&id).execute(db).await?;
        }
    }

    // Typed organisation rows are authoritative for names and encrypted
    // signing secrets; plaintext compatibility fields are never written back.
    let orgs: Vec<(String, String, Option<Vec<u8>>)> =
        sqlx::query_as("select id, name, event_secret_ciphertext from organizations")
            .fetch_all(db).await?;
    for (id, name, ciphertext) in orgs {
        let secret = match ciphertext {
            Some(bytes) => decrypt_webhook_secret(&bytes)
                .map_err(|error| sqlx::Error::Decode(Box::new(std::io::Error::other(error.1))))?,
            None => s.orgs.get(&id).map(|record| record.secret.clone()).unwrap_or_default(),
        };
        s.orgs.entry(id).and_modify(|record| {
            record.name = name.clone();
            record.secret = secret.clone();
        }).or_insert(Org { name, secret });
    }
    // The typed api_keys table is authoritative. Do not resurrect revoked keys
    // from older compatibility records during a restart.
    s.keys.clear();
    let keys: Vec<(String, String)> =
        sqlx::query_as("select key_hash, organization_id from api_keys where revoked_at is null")
            .fetch_all(db).await?;
    for (key_hash, org) in keys { s.keys.insert(key_hash, org); }

    let invoices: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object(            'id', id, 'org', organization_id, 'reference', reference,            'customer', coalesce(customer_reference, ''), 'amount', amount_minor,            'paid', amount_paid_minor, 'status', status        ) from invoices"
    ).fetch_all(db).await?;
    for value in invoices {
        let id = text(&value, "id");
        let org = text(&value, "org");
        let status = match text(&value, "status").as_str() {
            "paid" => InvStatus::Paid,
            "partially_paid" => InvStatus::PartiallyPaid,
            "overpaid" => InvStatus::Overpaid,
            _ => InvStatus::Open,
        };
        let invoice = Invoice {
            id: id.clone(), org, reference: text(&value, "reference"),
            customer: text(&value, "customer"),
            amount: value["amount"].as_i64().unwrap_or_default(),
            paid: value["paid"].as_i64().unwrap_or_default(), status,
        };
        if let Some(existing) = s.invoices.iter_mut().find(|i| i.id == id) {
            *existing = invoice;
        } else { s.invoices.push(invoice); }
    }

    let payments: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object(            'id', p.id, 'org', p.organization_id, 'amount', p.amount_minor,            'currency', trim(p.currency), 'reference', p.reference,            'provider', p.provider, 'status', p.status,            'reconciliation', p.reconciliation_status,            'invoice', i.reference, 'created_at', extract(epoch from p.created_at)::bigint,            'attempts', coalesce((                select jsonb_agg(jsonb_build_object(                    'provider', a.provider, 'ok', (a.status = 'succeeded'),                    'message', coalesce(a.provider_reference, a.failure_message, '')                ) order by a.created_at)                from payment_attempts a                where a.payment_id = p.id and a.organization_id = p.organization_id            ), '[]'::jsonb)        ) from payments p        left join invoices i on i.id = p.invoice_id and i.organization_id = p.organization_id"
    ).fetch_all(db).await?;
    for value in payments {
        let id = text(&value, "id");
        let org = text(&value, "org");
        let reconciliation = match text(&value, "reconciliation").as_str() {
            "matched" => Recon::Matched,
            "partial" => Recon::Partial,
            "overpaid" => Recon::Overpaid,
            "unmatched" => Recon::Unmatched,
            "exception" => Recon::Exception,
            _ => Recon::Pending,
        };
        let attempts: Vec<Attempt> = serde_json::from_value(value["attempts"].clone())
            .unwrap_or_default();
        let payment = Payment {
            id: id.clone(), org, amount: value["amount"].as_i64().unwrap_or_default(),
            currency: text(&value, "currency"),
            reference: value["reference"].as_str().map(str::to_owned),
            provider: value["provider"].as_str().map(str::to_owned),
            status: text(&value, "status"), attempts, reconciliation,
            invoice: value["invoice"].as_str().map(str::to_owned),
            created_at: value["created_at"].as_u64().unwrap_or_default(),
        };
        if let Some(existing) = s.payments.iter_mut().find(|p| p.id == id) {
            *existing = payment;
        } else { s.payments.push(payment); }
    }

    let idempotency: Vec<(String, String, String, String)> = sqlx::query_as(
        "select organization_id, idempotency_key, coalesce(payment_id, ''), request_hash from idempotency_keys"
    ).fetch_all(db).await?;
    for (org, key, payment, request_hash) in idempotency {
        s.idem.insert(format!("{org}:{key}"), (payment, request_hash));
    }
    Ok(s)
}

async fn db_payments(db: &PgPool, org: &str, payment_id: Option<&str>) -> Result<Vec<Payment>, sqlx::Error> {
    let rows: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object(            'id', p.id, 'amount', p.amount_minor, 'currency', trim(p.currency),            'reference', p.reference, 'provider', p.provider, 'status', p.status,            'reconciliation', p.reconciliation_status, 'invoice', i.reference,            'created_at', extract(epoch from p.created_at)::bigint,            'attempts', coalesce((                select jsonb_agg(jsonb_build_object(                    'provider', a.provider, 'ok', (a.status = 'succeeded'),                    'message', coalesce(a.provider_reference, a.failure_message, '')                ) order by a.created_at)                from payment_attempts a                where a.payment_id = p.id and a.organization_id = p.organization_id            ), '[]'::jsonb)         ) from payments p         left join invoices i on i.id = p.invoice_id and i.organization_id = p.organization_id         where p.organization_id = $1 and ($2::text is null or p.id = $2)         order by p.created_at desc, p.id desc"
    ).bind(org).bind(payment_id).fetch_all(db).await?;
    rows.into_iter()
        .map(serde_json::from_value::<Payment>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| sqlx::Error::Decode(Box::new(error)))
}

fn invoice_from_db_json(value: Value) -> Invoice {
    let status = match value["status"].as_str().unwrap_or_default() {
        "paid" => InvStatus::Paid,
        "partially_paid" => InvStatus::PartiallyPaid,
        "overpaid" => InvStatus::Overpaid,
        _ => InvStatus::Open,
    };
    Invoice {
        id: value["id"].as_str().unwrap_or_default().to_string(),
        org: value["org"].as_str().unwrap_or_default().to_string(),
        reference: value["reference"].as_str().unwrap_or_default().to_string(),
        customer: value["customer"].as_str().unwrap_or_default().to_string(),
        amount: value["amount"].as_i64().unwrap_or_default(),
        paid: value["paid"].as_i64().unwrap_or_default(),
        status,
    }
}

// ---------- HTTP ----------
fn auth(s: &Store, h: &HeaderMap) -> Result<String, ApiErr> {
    let t = h.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(ApiErr(StatusCode::UNAUTHORIZED, "missing bearer API key".into()))?;
    s.keys.get(&hash(t)).cloned().ok_or(ApiErr(StatusCode::UNAUTHORIZED, "invalid API key".into()))
}

fn constant_time_equal(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0_u8;
    for (a, b) in left.iter().zip(right.iter()) {
        difference |= *a ^ *b;
    }
    difference == 0
}

#[derive(Deserialize)]
struct NewOrg { name: String }
async fn h_org(State(a): State<App>, h: HeaderMap, Json(b): Json<NewOrg>) -> Out {
    // Persistent deployments require an operator-issued invite token. In-memory
    // local development remains open so the sandbox can be explored without setup.
    if a.db.is_some() {
        let expected = std::env::var("PAYNEXA_SIGNUP_TOKEN")
            .ok()
            .filter(|token| token.len() >= 32)
            .ok_or(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "organisation signup is disabled; configure a PAYNEXA_SIGNUP_TOKEN of at least 32 characters".into()))?;
        let provided = h.get("x-paynexa-signup-token")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        if !constant_time_equal(expected.as_bytes(), provided.as_bytes()) {
            return Err(ApiErr(StatusCode::UNAUTHORIZED, "a valid organisation invite token is required".into()));
        }
    }

    let name = b.name.trim();
    if name.is_empty() { return Err(bad("name is required")); }
    if name.len() > 160 { return Err(bad("organisation name must be 160 characters or fewer")); }
    // Persist the tenant and hashed API key together before exposing credentials.
    let id = uid("org");
    let key = format!("nc_test_{}", uuid::Uuid::new_v4().simple());
    let secret = format!("whsec_{}", uuid::Uuid::new_v4().simple());
    let key_prefix = key[..16].to_string();
    if let Some(db) = &a.db {
        let encrypted_event_secret = encrypt_webhook_secret(&secret)?;
        let mut tx = db.begin().await.map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "database unavailable".into()))?;
        sqlx::query("insert into organizations (id, name, webhook_secret_hash, event_secret_ciphertext) values ($1, $2, $3, $4)")
            .bind(&id).bind(name).bind(hash(&secret)).bind(encrypted_event_secret).execute(&mut *tx).await
            .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not create organisation".into()))?;
        sqlx::query("insert into api_keys (id, organization_id, key_hash, key_prefix, label) values ($1, $2, $3, $4, 'default')")
            .bind(uuid::Uuid::new_v4()).bind(&id).bind(hash(&key)).bind(&key_prefix).execute(&mut *tx).await
            .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not create API key".into()))?;
        sqlx::query("insert into audit_logs (id, organization_id, actor_type, action, resource_type, resource_id, metadata) values ($1, $2, 'signup_invite', 'organization.created', 'organization', $3, $4)")
            .bind(uuid::Uuid::new_v4()).bind(&id).bind(&id).bind(json!({ "name": name }))
            .execute(&mut *tx).await
            .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not record organisation creation".into()))?;
        tx.commit().await.map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not commit organisation".into()))?;
    }
    {
        let mut s = a.lock();
        s.keys.insert(hash(&key), id.clone());
        s.orgs.insert(id.clone(), Org { name: name.into(), secret: secret.clone() });
        s.touch("org", id.clone());
        s.touch("key", hash(&key));
    }
    a.flush().await;
    ok(StatusCode::CREATED, json!({ "org_id": id, "api_key": key, "webhook_secret": secret, "note": "store the API key now; it is not shown again" }))
}

#[derive(Deserialize)]
struct NewApiKey {
    #[serde(default)]
    label: String,
    #[serde(default)]
    scopes: Vec<String>,
}

#[derive(Clone, Deserialize)]
struct SettlementImport {
    provider: String,
    batch_reference: String,
    currency: String,
    #[serde(default)]
    settlement_date: Option<String>,
    items: Vec<SettlementItemInput>,
}

#[derive(Clone, Deserialize)]
struct SettlementItemInput {
    provider_reference: String,
    gross_amount_minor: i64,
    fee_amount_minor: i64,
    net_amount_minor: i64,
    #[serde(default)]
    currency: Option<String>,
}

#[derive(Deserialize)]
struct ManualSettlementMatch {
    payment_id: String,
    reason: String,
}

struct PreparedSettlementItem {
    id: uuid::Uuid,
    input: SettlementItemInput,
    currency: String,
    payment_id: Option<String>,
    status: String,
}

const API_SCOPES: &[&str] = &[
    "api_keys:read", "api_keys:write",
    "payments:read", "payments:write",
    "invoices:read", "invoices:write",
    "providers:read", "providers:write",
    "reconciliation:read", "reconciliation:write",
    "events:read",
    "webhooks:read", "webhooks:write",
    "audit_logs:read",
    "settlements:read", "settlements:write",
];

fn normalise_scopes(requested: &[String]) -> Result<Vec<String>, ApiErr> {
    if requested.is_empty() {
        return Ok(vec!["*".into()]);
    }
    let mut scopes = Vec::with_capacity(requested.len());
    for value in requested {
        let scope = value.trim();
        if scope != "*" && !API_SCOPES.contains(&scope) {
            return Err(bad("unknown API key scope"));
        }
        if scopes.iter().any(|existing| existing == scope) {
            return Err(bad("duplicate API key scope"));
        }
        scopes.push(scope.to_string());
    }
    if scopes.contains(&"*".to_string()) && scopes.len() != 1 {
        return Err(bad("wildcard scope cannot be combined with other scopes"));
    }
    Ok(scopes)
}

fn required_scope(method: &Method, path: &str) -> Option<&'static str> {
    if path == "/v1/api-keys" || path.starts_with("/v1/api-keys/") {
        return Some(if method == Method::GET { "api_keys:read" } else { "api_keys:write" });
    }
    if path == "/v1/payments" || path.starts_with("/v1/payments/") {
        if method == Method::GET { return Some("payments:read"); }
        if method == Method::POST { return Some("payments:write"); }
        return None;
    }
    if path == "/v1/invoices" {
        if method == Method::GET { return Some("invoices:read"); }
        if method == Method::POST { return Some("invoices:write"); }
        return None;
    }
    if path == "/v1/providers" && method == Method::GET {
        return Some("providers:read");
    }
    if path.starts_with("/v1/providers/") && method == Method::POST {
        return Some("providers:write");
    }
    if path == "/v1/idempotency/unknown" && method == Method::GET {
        return Some("reconciliation:read");
    }
    if path == "/v1/reconciliation/run" && method == Method::POST {
        return Some("reconciliation:write");
    }
    if path.starts_with("/v1/reconciliation/") && method == Method::POST {
        return Some("reconciliation:write");
    }
    if path == "/v1/reconciliation" && method == Method::GET {
        return Some("reconciliation:read");
    }
    if path == "/v1/events" && method == Method::GET {
        return Some("events:read");
    }
    if path == "/v1/audit-logs" && method == Method::GET {
        return Some("audit_logs:read");
    }
    if path == "/v1/settlements" || path.starts_with("/v1/settlements/") {
        if method == Method::GET { return Some("settlements:read"); }
        if method == Method::POST { return Some("settlements:write"); }
        return None;
    }
    if path.starts_with("/v1/webhooks") {
        if method == Method::GET { return Some("webhooks:read"); }
        if method == Method::POST || method == Method::PATCH || method == Method::DELETE {
            return Some("webhooks:write");
        }
        return None;
    }
    None
}

fn scope_allows(scopes: &[String], required: Option<&str>) -> bool {
    match required {
        Some(needed) => scopes.iter().any(|scope| scope == "*" || scope == needed),
        // Unknown/new routes are denied to restricted keys until explicitly mapped.
        None => scopes.iter().any(|scope| scope == "*"),
    }
}

async fn h_api_keys(State(a): State<App>, h: HeaderMap) -> Out {
    let org = { let s = a.lock(); auth(&s, &h)? };
    let current_hash = h.get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(hash);
    let db = a.db.as_ref().ok_or(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "API key management requires PostgreSQL".into()))?;
    let mut rows: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('id', id, 'label', label, 'key_prefix', key_prefix, 'created_at', created_at, 'last_used_at', last_used_at, 'revoked_at', revoked_at, 'scopes', scopes, 'key_hash', key_hash) from api_keys where organization_id = $1 order by created_at desc"
    ).bind(&org).fetch_all(db).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load API keys".into()))?;
    for row in &mut rows {
        let is_current = current_hash.as_deref() == row["key_hash"].as_str();
        if let Some(object) = row.as_object_mut() {
            let _ = object.remove("key_hash");
            object.insert("is_current".into(), json!(is_current));
        }
    }
    ok(StatusCode::OK, rows)
}

async fn h_api_key_create(State(a): State<App>, h: HeaderMap, Json(b): Json<NewApiKey>) -> Out {
    let org = { let s = a.lock(); auth(&s, &h)? };
    let label = b.label.trim();
    let label = if label.is_empty() { "API key" } else { label };
    if label.len() > 80 {
        return Err(bad("API key label must be 80 characters or fewer"));
    }
    let scopes = normalise_scopes(&b.scopes)?;
    let db = a.db.as_ref().ok_or(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "API key management requires PostgreSQL".into()))?;
    let id = uuid::Uuid::new_v4();
    let key = format!("nc_test_{}", uuid::Uuid::new_v4().simple());
    let key_hash = hash(&key);
    let key_prefix = key[..16].to_string();
    let mut tx = db.begin().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "database unavailable".into()))?;
    sqlx::query("insert into api_keys (id, organization_id, key_hash, key_prefix, label, scopes) values ($1, $2, $3, $4, $5, $6)")
        .bind(id).bind(&org).bind(&key_hash).bind(&key_prefix).bind(label).bind(&scopes).execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not create API key".into()))?;
    sqlx::query("insert into audit_logs (id, organization_id, actor_type, action, resource_type, resource_id, metadata) values ($1, $2, 'api_key', 'api_key.created', 'api_key', $3, $4)")
        .bind(uuid::Uuid::new_v4()).bind(&org).bind(id.to_string()).bind(json!({ "label": label, "scopes": &scopes }))
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not audit API key creation".into()))?;
    tx.commit().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not commit API key".into()))?;
    {
        let mut store = a.lock();
        store.keys.insert(key_hash.clone(), org);
        store.touch("key", key_hash);
    }
    a.flush().await;
    ok(StatusCode::CREATED, json!({
        "id": id.to_string(), "label": label, "key_prefix": key_prefix,
        "api_key": key, "note": "copy this API key now; it is only shown once"
    }))
}

async fn h_api_key_rotate(
    State(a): State<App>, h: HeaderMap, Path(id): Path<String>,
) -> Out {
    let org = { let s = a.lock(); auth(&s, &h)? };
    let old_id = uuid::Uuid::parse_str(&id)
        .map_err(|_| ApiErr(StatusCode::NOT_FOUND, "API key not found".into()))?;
    let db = a.db.as_ref().ok_or(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "API key management requires PostgreSQL".into()))?;
    let mut tx = db.begin().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "database unavailable".into()))?;
    let old_key: Option<(String, String, Vec<String>)> = sqlx::query_as(
        "update api_keys set revoked_at = now() where id = $1 and organization_id = $2 and revoked_at is null returning key_hash, label, scopes"
    ).bind(old_id).bind(&org).fetch_optional(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not rotate API key".into()))?;
    let Some((old_hash, old_label, old_scopes)) = old_key else {
        return Err(ApiErr(StatusCode::NOT_FOUND, "active API key not found".into()));
    };
    let new_id = uuid::Uuid::new_v4();
    let key = format!("nc_test_{}", uuid::Uuid::new_v4().simple());
    let new_hash = hash(&key);
    let key_prefix = key[..16].to_string();
    sqlx::query("insert into api_keys (id, organization_id, key_hash, key_prefix, label, scopes) values ($1, $2, $3, $4, $5, $6)")
        .bind(new_id).bind(&org).bind(&new_hash).bind(&key_prefix).bind(&old_label).bind(&old_scopes).execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not create replacement API key".into()))?;
    sqlx::query("insert into audit_logs (id, organization_id, actor_type, action, resource_type, resource_id, metadata) values ($1, $2, 'api_key', 'api_key.rotated', 'api_key', $3, $4)")
        .bind(uuid::Uuid::new_v4()).bind(&org).bind(new_id.to_string())
        .bind(json!({ "replaced_key_id": old_id.to_string() }))
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not audit API key rotation".into()))?;
    tx.commit().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not commit API key rotation".into()))?;
    {
        let mut store = a.lock();
        store.keys.remove(&old_hash);
        store.keys.insert(new_hash.clone(), org);
        store.touch("key", new_hash);
    }
    a.flush().await;
    ok(StatusCode::OK, json!({
        "id": new_id.to_string(), "replaced_id": old_id.to_string(),
        "key_prefix": key_prefix, "scopes": old_scopes, "api_key": key,
        "note": "the old API key has been revoked; copy the replacement key now"
    }))
}

async fn h_api_key_revoke(
    State(a): State<App>, h: HeaderMap, Path(id): Path<String>,
) -> Out {
    let org = { let s = a.lock(); auth(&s, &h)? };
    let key_id = uuid::Uuid::parse_str(&id)
        .map_err(|_| ApiErr(StatusCode::NOT_FOUND, "API key not found".into()))?;
    let db = a.db.as_ref().ok_or(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "API key management requires PostgreSQL".into()))?;
    let mut tx = db.begin().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "database unavailable".into()))?;
    let old_hash: Option<String> = sqlx::query_scalar(
        "update api_keys set revoked_at = now() where id = $1 and organization_id = $2 and revoked_at is null returning key_hash"
    ).bind(key_id).bind(&org).fetch_optional(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not revoke API key".into()))?;
    let Some(old_hash) = old_hash else {
        return Err(ApiErr(StatusCode::NOT_FOUND, "active API key not found".into()));
    };
    sqlx::query("insert into audit_logs (id, organization_id, actor_type, action, resource_type, resource_id, metadata) values ($1, $2, 'api_key', 'api_key.revoked', 'api_key', $3, '{}'::jsonb)")
        .bind(uuid::Uuid::new_v4()).bind(&org).bind(key_id.to_string())
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not audit API key revocation".into()))?;
    tx.commit().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not commit API key revocation".into()))?;
    {
        let mut store = a.lock();
        store.keys.remove(&old_hash);
    }
    ok(StatusCode::OK, json!({ "id": key_id.to_string(), "revoked": true }))
}

#[derive(Deserialize)]
struct NewWebhookEndpoint {
    url: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    event_types: Vec<String>,
}
fn valid_webhook_url(raw: &str) -> Result<String, ApiErr> {
    if raw.len() > 2048 { return Err(bad("webhook URL is too long")); }
    let parsed = Url::parse(raw).map_err(|_| bad("webhook URL must be a valid HTTPS URL"))?;
    if parsed.scheme() != "https" || parsed.host_str().is_none()
        || !parsed.username().is_empty() || parsed.password().is_some()
        || parsed.fragment().is_some() {
        return Err(bad("webhook URL must use HTTPS and cannot contain credentials or a fragment"));
    }
    let host = parsed.host_str().unwrap().trim_end_matches('.').to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local")
        || host == "metadata.google.internal" || host == "metadata" {
        return Err(bad("webhook host is not publicly routable"));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        let blocked = match ip {
            IpAddr::V4(v) => v.is_loopback() || v.is_private() || v.is_link_local()
                || v.is_unspecified() || v.is_broadcast() || v.octets()[0] >= 224,
            IpAddr::V6(v) => v.is_loopback() || v.is_unspecified() || v.is_unique_local()
                || v.is_unicast_link_local() || v.is_multicast(),
        };
        if blocked { return Err(bad("webhook host must be a public address")); }
    }
    Ok(parsed.to_string())
}
fn webhook_encryption_key() -> Result<Vec<u8>, ApiErr> {
    let encoded = std::env::var("WEBHOOK_ENCRYPTION_KEY")
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "webhook encryption is not configured".into()))?;
    let key = hex::decode(encoded)
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "WEBHOOK_ENCRYPTION_KEY must be 64 hexadecimal characters".into()))?;
    if key.len() != 32 {
        return Err(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "WEBHOOK_ENCRYPTION_KEY must decode to 32 bytes".into()));
    }
    Ok(key)
}

fn encrypt_secret_with_key(secret: &str, key: &[u8]) -> Result<Vec<u8>, ApiErr> {
    if key.len() != 32 {
        return Err(ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "secret encryption key must contain 32 bytes".into()));
    }
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|_| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "could not initialise secret encryption".into()))?;
    let nonce_bytes = uuid::Uuid::new_v4().as_bytes()[..12].to_vec();
    let encrypted = cipher.encrypt(Nonce::from_slice(&nonce_bytes), secret.as_bytes())
        .map_err(|_| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "could not encrypt secret".into()))?;
    let mut stored = nonce_bytes;
    stored.extend(encrypted);
    Ok(stored)
}

fn decrypt_secret_with_key(stored: &[u8], key: &[u8]) -> Result<String, ApiErr> {
    const NONCE_LENGTH: usize = 12;
    const AUTH_TAG_LENGTH: usize = 16;
    if key.len() != 32 || stored.len() < NONCE_LENGTH + AUTH_TAG_LENGTH {
        return Err(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "stored event secret cannot be decrypted".into()));
    }
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "stored event secret cannot be decrypted".into()))?;
    let (nonce, ciphertext) = stored.split_at(NONCE_LENGTH);
    let plaintext = cipher.decrypt(Nonce::from_slice(nonce), ciphertext)
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "stored event secret cannot be decrypted; verify WEBHOOK_ENCRYPTION_KEY".into()))?;
    String::from_utf8(plaintext)
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "stored event secret is not valid text".into()))
}

fn encrypt_webhook_secret(secret: &str) -> Result<Vec<u8>, ApiErr> {
    let key = webhook_encryption_key()?;
    encrypt_secret_with_key(secret, &key)
}

fn decrypt_webhook_secret(stored: &[u8]) -> Result<String, ApiErr> {
    let key = webhook_encryption_key()?;
    decrypt_secret_with_key(stored, &key)
}
async fn h_webhook_create(State(a): State<App>, h: HeaderMap, Json(b): Json<NewWebhookEndpoint>) -> Out {
    let org = { let s = a.lock(); auth(&s, &h)? };
    let db = a.db.as_ref().ok_or(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "webhook endpoints require PostgreSQL".into()))?;
    let url = valid_webhook_url(b.url.trim())?;
    if b.description.len() > 160 || b.event_types.len() > 32
        || b.event_types.iter().any(|v| v.is_empty() || v.len() > 100 || !v.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'_' || c == b'-')) {
        return Err(bad("description or event type is invalid"));
    }
    let secret = format!("whsec_{}", uuid::Uuid::new_v4().simple());
    let ciphertext = encrypt_webhook_secret(&secret)?;
    let id = uuid::Uuid::new_v4();
    let mut tx = db.begin().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "database unavailable".into()))?;
    sqlx::query("insert into webhook_endpoints (id, organization_id, url, secret_ciphertext, description, event_types) values ($1, $2, $3, $4, $5, $6)")
        .bind(id).bind(&org).bind(&url).bind(ciphertext).bind(b.description.trim()).bind(&b.event_types)
        .execute(&mut *tx).await.map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not save webhook endpoint".into()))?;
    sqlx::query("insert into audit_logs (id, organization_id, actor_type, action, resource_type, resource_id, metadata) values ($1, $2, 'api_key', 'webhook.endpoint.created', 'webhook_endpoint', $3, $4)")
        .bind(uuid::Uuid::new_v4()).bind(&org).bind(id.to_string())
        .bind(json!({ "description": b.description.trim(), "event_types": &b.event_types }))
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not audit webhook endpoint creation".into()))?;
    tx.commit().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not commit webhook endpoint".into()))?;
    ok(StatusCode::CREATED, json!({
        "id": id.to_string(), "url": url, "description": b.description.trim(),
        "event_types": b.event_types, "enabled": true, "signing_secret": secret,
        "note": "copy the signing secret now; it is only shown once"
    }))
}

#[derive(Deserialize)]
struct WebhookEndpointUpdate { enabled: bool }
async fn h_webhook_update(
    State(a): State<App>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<WebhookEndpointUpdate>,
) -> Out {
    let org = { let s = a.lock(); auth(&s, &h)? };
    let db = a.db.as_ref().ok_or(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "webhook endpoints require PostgreSQL".into()))?;
    let id = uuid::Uuid::parse_str(&id).map_err(|_| ApiErr(StatusCode::NOT_FOUND, "webhook endpoint not found".into()))?;
    let mut tx = db.begin().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "database unavailable".into()))?;
    let result = sqlx::query("update webhook_endpoints set enabled = $3, updated_at = now() where id = $1 and organization_id = $2")
        .bind(id).bind(&org).bind(b.enabled).execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not update webhook endpoint".into()))?;
    if result.rows_affected() == 0 { return Err(ApiErr(StatusCode::NOT_FOUND, "webhook endpoint not found".into())); }
    sqlx::query("insert into audit_logs (id, organization_id, actor_type, action, resource_type, resource_id, metadata) values ($1, $2, 'api_key', $3, 'webhook_endpoint', $4, $5)")
        .bind(uuid::Uuid::new_v4()).bind(&org)
        .bind(if b.enabled { "webhook.endpoint.enabled" } else { "webhook.endpoint.disabled" })
        .bind(id.to_string()).bind(json!({ "enabled": b.enabled }))
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not audit webhook endpoint update".into()))?;
    tx.commit().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not commit webhook endpoint update".into()))?;
    ok(StatusCode::OK, json!({ "id": id.to_string(), "enabled": b.enabled }))
}
async fn h_webhook_delete(State(a): State<App>, h: HeaderMap, Path(id): Path<String>) -> Out {
    let org = { let s = a.lock(); auth(&s, &h)? };
    let db = a.db.as_ref().ok_or(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "webhook endpoints require PostgreSQL".into()))?;
    let id = uuid::Uuid::parse_str(&id).map_err(|_| ApiErr(StatusCode::NOT_FOUND, "webhook endpoint not found".into()))?;
    let mut tx = db.begin().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "database unavailable".into()))?;
    let result = sqlx::query("delete from webhook_endpoints where id = $1 and organization_id = $2")
        .bind(id).bind(&org).execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not delete webhook endpoint".into()))?;
    if result.rows_affected() == 0 { return Err(ApiErr(StatusCode::NOT_FOUND, "webhook endpoint not found".into())); }
    sqlx::query("insert into audit_logs (id, organization_id, actor_type, action, resource_type, resource_id, metadata) values ($1, $2, 'api_key', 'webhook.endpoint.deleted', 'webhook_endpoint', $3, '{}'::jsonb)")
        .bind(uuid::Uuid::new_v4()).bind(&org).bind(id.to_string())
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not audit webhook endpoint deletion".into()))?;
    tx.commit().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not commit webhook endpoint deletion".into()))?;
    ok(StatusCode::OK, json!({ "id": id.to_string(), "deleted": true }))
}

async fn h_webhook_rotate_secret(
    State(a): State<App>, h: HeaderMap, Path(id): Path<String>,
) -> Out {
    let org = { let s = a.lock(); auth(&s, &h)? };
    let db = a.db.as_ref().ok_or(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "webhook endpoints require PostgreSQL".into()))?;
    let id = uuid::Uuid::parse_str(&id).map_err(|_| ApiErr(StatusCode::NOT_FOUND, "webhook endpoint not found".into()))?;
    let secret = format!("whsec_{}", uuid::Uuid::new_v4().simple());
    let ciphertext = encrypt_webhook_secret(&secret)?;
    let mut tx = db.begin().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "database unavailable".into()))?;
    let result = sqlx::query("update webhook_endpoints set secret_ciphertext = $3, updated_at = now() where id = $1 and organization_id = $2")
        .bind(id).bind(&org).bind(ciphertext).execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not rotate webhook signing secret".into()))?;
    if result.rows_affected() == 0 { return Err(ApiErr(StatusCode::NOT_FOUND, "webhook endpoint not found".into())); }
    sqlx::query("insert into audit_logs (id, organization_id, actor_type, action, resource_type, resource_id, metadata) values ($1, $2, 'api_key', 'webhook.secret.rotated', 'webhook_endpoint', $3, '{}'::jsonb)")
        .bind(uuid::Uuid::new_v4()).bind(&org).bind(id.to_string())
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not audit webhook secret rotation".into()))?;
    tx.commit().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not commit webhook secret rotation".into()))?;
    ok(StatusCode::OK, json!({
        "id": id.to_string(), "signing_secret": secret,
        "note": "copy the new signing secret now; it is only shown once"
    }))
}

async fn h_webhook_deliveries(
    State(a): State<App>, h: HeaderMap, Path(id): Path<String>,
) -> Out {
    let org = { let s = a.lock(); auth(&s, &h)? };
    let db = a.db.as_ref().ok_or(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "webhook delivery history requires PostgreSQL".into()))?;
    let id = uuid::Uuid::parse_str(&id).map_err(|_| ApiErr(StatusCode::NOT_FOUND, "webhook endpoint not found".into()))?;
    let endpoint_exists: bool = sqlx::query_scalar(
        "select exists(select 1 from webhook_endpoints where id = $1 and organization_id = $2)"
    ).bind(id).bind(&org).fetch_one(db).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not verify webhook endpoint".into()))?;
    if !endpoint_exists { return Err(ApiErr(StatusCode::NOT_FOUND, "webhook endpoint not found".into())); }
    let rows: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('id', d.id, 'event_id', d.event_id, 'status', d.status, 'attempts', d.attempts, 'next_attempt_at', d.next_attempt_at, 'delivered_at', d.delivered_at, 'last_http_status', d.last_http_status, 'last_error', d.last_error, 'created_at', d.created_at) from webhook_deliveries d where d.endpoint_id = $1 and d.organization_id = $2 order by d.created_at desc limit 100"
    ).bind(id).bind(org).fetch_all(db).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load webhook delivery history".into()))?;
    ok(StatusCode::OK, rows)
}

async fn h_webhook_list(State(a): State<App>, h: HeaderMap) -> Out {
    let org = { let s = a.lock(); auth(&s, &h)? };
    let db = a.db.as_ref().ok_or(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "webhook endpoints require PostgreSQL".into()))?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('id', id, 'url', url, 'description', description, 'event_types', event_types, 'enabled', enabled, 'created_at', created_at) from webhook_endpoints where organization_id = $1 order by created_at desc"
    ).bind(org).fetch_all(db).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load webhook endpoints".into()))?;
    ok(StatusCode::OK, rows)
}

async fn h_providers(State(a): State<App>, h: HeaderMap) -> Out {
    let s = a.lock();
    let org = auth(&s, &h)?;
    let list: Vec<Value> = adapters().iter().map(|x| json!({ "id": x.id(), "up": s.health.get(&format!("{org}:{}", x.id())).copied().unwrap_or(true) })).collect();
    ok(StatusCode::OK, list)
}
#[derive(Deserialize)]
struct Health { up: bool }
async fn h_health(State(a): State<App>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<Health>) -> Out {
    {
        let mut s = a.lock();
        let org = auth(&s, &h)?;
        if !adapters().iter().any(|x| x.id() == id) { return Err(ApiErr(StatusCode::NOT_FOUND, "unknown provider".into())); }
        let k = format!("{org}:{id}");
        s.health.insert(k.clone(), b.up);
        s.touch("health", k);
    }
    a.flush().await;
    ok(StatusCode::OK, json!({ "id": id, "up": b.up }))
}

#[derive(Deserialize)]
struct NewInv { reference: String, amount: i64, #[serde(default)] customer: String }
async fn h_inv_new(State(a): State<App>, h: HeaderMap, Json(b): Json<NewInv>) -> Out {
    if b.amount <= 0 || b.reference.trim().is_empty() { return Err(bad("reference and a positive amount are required")); }
    if b.reference.len() > 120 || b.customer.len() > 200 { return Err(bad("invoice reference or customer is too long")); }
    let org = {
        let s = a.lock();
        auth(&s, &h)?
    };
    let inv = Invoice { id: uid("inv"), org: org.clone(), reference: b.reference.trim().into(), customer: b.customer.trim().into(), amount: b.amount, paid: 0, status: InvStatus::Open };
    if let Some(db) = &a.db {
        let result = sqlx::query("insert into invoices (id, organization_id, reference, customer_reference, amount_minor, amount_paid_minor, currency, status) values ($1, $2, $3, $4, $5, 0, 'KES', 'open')")
            .bind(&inv.id).bind(&org).bind(&inv.reference).bind(&inv.customer).bind(inv.amount).execute(db).await;
        if let Err(e) = result {
            if let sqlx::Error::Database(ref d) = e {
                if d.constraint() == Some("invoices_organization_id_reference_key") {
                    return Err(ApiErr(StatusCode::CONFLICT, "reference already exists".into()));
                }
            }
            return Err(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not persist invoice".into()));
        }
    }
    {
        let mut s = a.lock();
        if s.invoices.iter().any(|i| i.org == org && i.reference == inv.reference) {
            return Err(ApiErr(StatusCode::CONFLICT, "reference already exists".into()));
        }
        s.invoices.push(inv.clone());
        s.touch("invoice", inv.id.clone());
    }
    a.flush().await;
    ok(StatusCode::CREATED, inv)
}
async fn h_inv_list(State(a): State<App>, h: HeaderMap) -> Out {
    let org = { let s = a.lock(); auth(&s, &h)? };
    if let Some(db) = &a.db {
        let rows: Vec<Value> = sqlx::query_scalar(
            "select jsonb_build_object(                'id', id, 'org', organization_id, 'reference', reference,                'customer', coalesce(customer_reference, ''), 'amount', amount_minor,                'paid', amount_paid_minor, 'status', status             ) from invoices where organization_id = $1             order by created_at desc, id desc"
        ).bind(&org).fetch_all(db).await
            .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load invoices".into()))?;
        return ok(StatusCode::OK, rows.into_iter().map(invoice_from_db_json).collect::<Vec<_>>());
    }
    let s = a.lock();
    ok(StatusCode::OK, s.invoices.iter().filter(|i| i.org == org).cloned().collect::<Vec<_>>())
}

async fn h_pay(State(a): State<App>, h: HeaderMap, Json(b): Json<PayReq>) -> Out {
    let idem = if let Some(raw) = h.get("idempotency-key") {
        let key = raw.to_str().map_err(|_| bad("idempotency key must be valid ASCII"))?;
        if key.trim().is_empty() || key.len() > 128 || key.trim() != key || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(bad("idempotency key must be 1-128 printable ASCII characters without surrounding whitespace"));
        }
        Some(key.to_string())
    } else { None };
    if a.db.is_some() && idem.is_none() {
        return Err(bad("Idempotency-Key is required for payment requests when PostgreSQL is configured"));
    }
    let org = {
        let s = a.lock();
        auth(&s, &h)?
    };
    let request_hash = hex::encode(Sha256::digest(serde_json::to_vec(&b).map_err(|_| bad("invalid payment request"))?));

    // Claim the tenant-scoped idempotency key before processing. The unique
    // database key serializes requests even when multiple API instances run.
    if let (Some(db), Some(key)) = (&a.db, &idem) {
        let inserted = sqlx::query("insert into idempotency_keys (organization_id, idempotency_key, request_hash, state, payment_reference, amount_minor, currency) values ($1, $2, $3, 'processing', $4, $5, $6) on conflict (organization_id, idempotency_key) do nothing")
            .bind(&org).bind(key).bind(&request_hash).bind(&b.reference).bind(b.amount).bind(&b.currency).execute(db).await
            .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not reserve idempotency key".into()))?
            .rows_affected() == 1;
        if !inserted {
            let row: (String, Option<Value>, String, bool) = sqlx::query_as(
                "select request_hash, response_body, state, created_at < now() - interval '5 minutes' \
                 from idempotency_keys where organization_id = $1 and idempotency_key = $2"
            )
                .bind(&org).bind(key).fetch_one(db).await
                .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not read idempotency record".into()))?;
            if row.0 != request_hash {
                return Err(ApiErr(StatusCode::CONFLICT, "idempotency key was already used with a different request".into()));
            }
            if row.2 == "unknown" {
                return Err(ApiErr(StatusCode::CONFLICT, "payment outcome is unknown; do not retry this payment until the provider outcome has been checked".into()));
            }
            if let Some(body) = row.1 {
                if row.2 != "completed" {
                    return Err(ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "idempotency response state is inconsistent".into()));
                }
                let mut payment: Payment = serde_json::from_value(body).map_err(|_| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "stored idempotency response is invalid".into()))?;
                payment.org = org;
                return ok(StatusCode::OK, payment);
            }
            if row.2 == "completed" {
                return Err(ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "completed idempotency record has no response".into()));
            }
            if row.3 {
                sqlx::query("update idempotency_keys set state = 'unknown' where organization_id = $1 and idempotency_key = $2 and state = 'processing' and response_body is null")
                    .bind(&org).bind(key).execute(db).await
                    .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not mark idempotency outcome unknown".into()))?;
                return Err(ApiErr(StatusCode::CONFLICT, "payment outcome is unknown; do not retry this payment until the provider outcome has been checked".into()));
            }
            return Err(ApiErr(StatusCode::CONFLICT, "a request with this idempotency key is still processing; retry shortly".into()));
        }
    }

    // Build the candidate payment against a private snapshot. Do not mutate
    // shared in-memory state until the typed PostgreSQL transaction commits.
    let mut staged = a.lock().clone();
    let result = pay(&mut staged, &org, b, idem.clone());
    let mut payment = match result {
        Ok(payment) => payment,
        Err(error) => {
            if let (Some(db), Some(key)) = (&a.db, &idem) {
                let _ = sqlx::query("delete from idempotency_keys where organization_id = $1 and idempotency_key = $2 and response_body is null")
                    .bind(&org).bind(key).execute(db).await;
            }
            return Err(error);
        }
    };

    if let Some(db) = &a.db {
        // Keep reservation cleanup outside the transaction closure so every
        // persistence error (including early validation returns) releases it.
        let mut persisted_invoice: Option<(String, i64, String)> = None;
        let persistence_result: Result<(), ApiErr> = async {
        let mut tx = db.begin().await.map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not start payment transaction".into()))?;
        let mut invoice_id: Option<String> = None;
        let mut reconciliation = "unmatched".to_string();

        if payment.status == "succeeded" {
            if let Some(reference) = payment.reference.as_deref() {
                let invoice = sqlx::query_as::<_, (String, i64, i64, String)>(
                    "select id, amount_minor, amount_paid_minor, currency::text from invoices where organization_id = $1 and reference = $2 for update"
                ).bind(&org).bind(reference).fetch_optional(&mut *tx).await
                    .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not reconcile invoice".into()))?;
                if let Some((id, amount, paid, currency)) = invoice {
                    if currency.trim() != payment.currency {
                        return Err(ApiErr(StatusCode::CONFLICT, "payment currency does not match invoice currency".into()));
                    }
                    invoice_id = Some(id.clone());
                    let total = paid.saturating_add(payment.amount);
                    reconciliation = (if payment.amount == amount.saturating_sub(paid) { "matched" }
                        else if payment.amount < amount.saturating_sub(paid) { "partial" } else { "overpaid" }).to_string();
                    payment.invoice = Some(reference.to_string());
                    payment.reconciliation = match reconciliation.as_str() {
                        "matched" => Recon::Matched,
                        "partial" => Recon::Partial,
                        "overpaid" => Recon::Overpaid,
                        _ => Recon::Unmatched,
                    };
                    persisted_invoice = Some((id, total, (if total == amount { "paid" } else if total < amount { "partially_paid" } else { "overpaid" }).to_string()));
                    let invoice_status = if total == amount { "paid" } else if total < amount { "partially_paid" } else { "overpaid" };
                    sqlx::query("update invoices set amount_paid_minor = $3, status = $4, updated_at = now() where id = $1 and organization_id = $2")
                        .bind(&invoice_id).bind(&org).bind(total).bind(invoice_status).execute(&mut *tx).await
                        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not update invoice balance".into()))?;
                }
            }
        }

        sqlx::query("insert into payments (id, organization_id, invoice_id, amount_minor, currency, reference, provider, provider_reference, status, reconciliation_status) values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)")
            .bind(&payment.id).bind(&org).bind(&invoice_id).bind(payment.amount).bind(&payment.currency)
            .bind(&payment.reference).bind(&payment.provider)
            .bind(payment.attempts.iter().find(|attempt| attempt.ok).map(|attempt| attempt.message.as_str()))
            .bind(&payment.status).bind(&reconciliation)
            .execute(&mut *tx).await.map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not persist payment".into()))?;

        for attempt in &payment.attempts {
            sqlx::query("insert into payment_attempts (id, payment_id, organization_id, provider, status, provider_reference, failure_message) values ($1, $2, $3, $4, $5, $6, $7)")
                .bind(uuid::Uuid::new_v4()).bind(&payment.id).bind(&org).bind(&attempt.provider)
                .bind(if attempt.ok { "succeeded" } else { "failed" })
                .bind(if attempt.ok { Some(attempt.message.as_str()) } else { None })
                .bind(if attempt.ok { None } else { Some(attempt.message.as_str()) })
                .execute(&mut *tx).await.map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not persist provider attempt".into()))?;
        }

        // Record a balanced clearing/payable journal for successful sandbox charges.
        if payment.status == "succeeded" {
            let journal_id = uuid::Uuid::new_v4();
            sqlx::query("insert into ledger_transactions (id, organization_id, payment_id, description) values ($1, $2, $3, $4)")
                .bind(journal_id).bind(&org).bind(&payment.id).bind("Sandbox payment received")
                .execute(&mut *tx).await.map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not create ledger journal".into()))?;
            for (account, direction) in [("provider_clearing", "debit"), ("merchant_payable", "credit")] {
                sqlx::query("insert into ledger_entries (id, transaction_id, organization_id, account_code, direction, amount_minor, currency) values ($1, $2, $3, $4, $5, $6, $7)")
                    .bind(uuid::Uuid::new_v4()).bind(journal_id).bind(&org).bind(account).bind(direction)
                    .bind(payment.amount).bind(&payment.currency).execute(&mut *tx).await
                    .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not post balanced ledger entries".into()))?;
            }
        }


        // Persist payment events and fan them out to subscribed tenant endpoints
        // in the same transaction as the payment and ledger journal.
        for event in staged.events.iter().filter(|event| event.org == org && event.body.contains(&payment.id)) {
            let payload: Value = serde_json::from_str(&event.body)
                .map_err(|_| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "could not encode webhook event".into()))?;
            sqlx::query("insert into webhook_events (id, organization_id, event_type, payload, signature) values ($1, $2, $3, $4, $5) on conflict (id) do nothing")
                .bind(&event.id).bind(&org).bind(&event.r#type).bind(payload).bind(&event.signature)
                .execute(&mut *tx).await
                .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not persist webhook event".into()))?;
            sqlx::query("insert into webhook_deliveries (id, organization_id, endpoint_id, event_id) select $1, organization_id, id, $2 from webhook_endpoints where organization_id = $3 and enabled = true and (cardinality(event_types) = 0 or $4 = any(event_types)) on conflict (endpoint_id, event_id) do nothing")
                .bind(uuid::Uuid::new_v4()).bind(&event.id).bind(&org).bind(&event.r#type)
                .execute(&mut *tx).await
                .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not enqueue webhook delivery".into()))?;
        }

        let body = serde_json::to_value(&payment).map_err(|_| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "could not encode payment".into()))?;
        if let Some(key) = &idem {
            sqlx::query("update idempotency_keys set state = 'completed', payment_id = $3, response_status = 201, response_body = $4 where organization_id = $1 and idempotency_key = $2")
                .bind(&org).bind(key).bind(&payment.id).bind(&body).execute(&mut *tx).await
                .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not complete idempotency record".into()))?;
        }
        tx.commit().await.map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not commit payment".into()))?;

            Ok(())
        }.await;
        if let Err(error) = persistence_result {
            if let Some(key) = &idem {
                // Provider execution has already been attempted. Keep the reservation
                // and mark it unknown instead of allowing a retry to charge again.
                let (provider, provider_reference, attempt_count) = unknown_provider_metadata(&payment);
                let _ = sqlx::query("update idempotency_keys set state = 'unknown', provider = $3, provider_reference = $4, provider_attempt_count = $5 where organization_id = $1 and idempotency_key = $2 and state = 'processing' and response_body is null")
                    .bind(&org).bind(key).bind(provider).bind(provider_reference).bind(attempt_count).execute(db).await;
            }
            return Err(error);
        }
        if let Some((invoice_id, total, status)) = persisted_invoice {
            if let Some(invoice) = staged.invoices.iter_mut().find(|invoice| invoice.id == invoice_id) {
                invoice.paid = total;
                invoice.status = match status.as_str() {
                    "paid" => InvStatus::Paid,
                    "partially_paid" => InvStatus::PartiallyPaid,
                    "overpaid" => InvStatus::Overpaid,
                    _ => InvStatus::Open,
                };
            }
            // Keep the staged reconciliation event aligned with the database-locked result.
            if let Some(event) = staged.events.iter_mut().rev().find(|event| event.r#type == "payment.reconciled" && event.body.contains(&payment.id)) {
                let body = json!({ "type": "payment.reconciled", "created_at": now(), "data": { "id": payment.id, "reconciliation": payment.reconciliation, "invoice": payment.invoice } }).to_string();
                event.body = body.clone();
                if let Some(org_record) = staged.orgs.get(&org) {
                    event.signature = sign(&org_record.secret, &body);
                }
            }
        }
    }

    // Publish only this payment's staged changes after durable persistence.
    // Merge by identity so unrelated concurrent requests are not overwritten.
    {
        let mut live = a.lock();
        if let Some(candidate) = staged.payments.iter().find(|p| p.id == payment.id).cloned() {
            if let Some(existing) = live.payments.iter_mut().find(|p| p.id == payment.id) {
                *existing = candidate;
            } else {
                live.payments.push(candidate);
            }
        }
        for candidate in &staged.invoices {
            if let Some(existing) = live.invoices.iter_mut().find(|i| i.id == candidate.id) {
                if existing.paid < candidate.paid {
                    *existing = candidate.clone();
                }
            }
        }
        let new_events: Vec<Event> = staged.events.iter()
            .filter(|e| !live.events.iter().any(|v| v.id == e.id))
            .cloned()
            .collect();
        live.events.extend(new_events);
        if let Some(key) = &idem {
            let storage_key = format!("{org}:{key}");
            live.idem.insert(storage_key.clone(), (payment.id.clone(), request_hash.clone()));
            live.touch("idem", storage_key);
        }
        live.touch("payment", payment.id.clone());
    }
    a.flush().await;
    ok(StatusCode::CREATED, payment)
}
async fn h_pay_list(State(a): State<App>, h: HeaderMap) -> Out {
    let org = { let s = a.lock(); auth(&s, &h)? };
    if let Some(db) = &a.db {
        let payments = db_payments(db, &org, None).await
            .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load payments".into()))?;
        return ok(StatusCode::OK, payments);
    }
    let s = a.lock();
    ok(StatusCode::OK, s.payments.iter().filter(|p| p.org == org).cloned().collect::<Vec<_>>())
}
async fn h_pay_get(State(a): State<App>, h: HeaderMap, Path(id): Path<String>) -> Out {
    let org = { let s = a.lock(); auth(&s, &h)? };
    if let Some(db) = &a.db {
        let mut payments = db_payments(db, &org, Some(&id)).await
            .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load payment".into()))?;
        let payment = payments.pop().ok_or(ApiErr(StatusCode::NOT_FOUND, "payment not found".into()))?;
        return ok(StatusCode::OK, payment);
    }
    let s = a.lock();
    let p = s.payments.iter().find(|p| p.org == org && p.id == id)
        .ok_or(ApiErr(StatusCode::NOT_FOUND, "payment not found".into()))?;
    ok(StatusCode::OK, p)
}

async fn h_unknown_idempotency(State(a): State<App>, h: HeaderMap) -> Out {
    let org = { let store = a.lock(); auth(&store, &h)? };
    let Some(db) = &a.db else {
        return ok(StatusCode::OK, json!([]));
    };
    let rows: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object( \
            'idempotency_key', idempotency_key, \
            'request_hash_prefix', left(request_hash, 12), \
            'payment_reference', payment_reference, \
            'amount_minor', amount_minor, \
            'currency', currency, \
            'provider', provider, \
            'provider_reference', provider_reference, \
            'provider_attempt_count', provider_attempt_count, \
            'created_at', created_at \
         ) from idempotency_keys \
         where organization_id = $1 and state = 'unknown' \
         order by created_at desc limit 100"
    ).bind(&org).fetch_all(db).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load unknown payment outcomes".into()))?;
    ok(StatusCode::OK, rows)
}

async fn h_recon(State(a): State<App>, h: HeaderMap) -> Out {
    let org = { let s = a.lock(); auth(&s, &h)? };
    let database_payments;
    let mine: Vec<Payment> = if let Some(db) = &a.db {
        database_payments = db_payments(db, &org, None).await
            .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load reconciliation data".into()))?;
        database_payments
    } else {
        let s = a.lock();
        s.payments.iter().filter(|p| p.org == org).cloned().collect()
    };
    let count = |r: Recon| mine.iter().filter(|p| p.reconciliation == r).count();
    let mut perf: HashMap<String, (u32, u32, i64)> = HashMap::new();
    for p in &mine {
        for at in &p.attempts {
            let e = perf.entry(at.provider.clone()).or_default();
            e.0 += 1;
            if at.ok { e.1 += 1; e.2 += p.amount; }
        }
    }
    let perf: Value = perf.into_iter().map(|(k, (t, w, v))| (k, json!({ "attempts": t, "successes": w, "volume": v }))).collect::<serde_json::Map<_, _>>().into();
    let needs_review: Vec<&Payment> = mine.iter().filter(|p| matches!(p.reconciliation, Recon::Partial | Recon::Overpaid | Recon::Unmatched | Recon::Exception)).collect();
    ok(StatusCode::OK, json!({
        "matched": count(Recon::Matched), "partial": count(Recon::Partial), "overpaid": count(Recon::Overpaid), "unmatched": count(Recon::Unmatched), "exception": count(Recon::Exception),
        "needs_review": needs_review, "provider_performance": perf,
    }))
}
async fn h_recon_run(State(a): State<App>, h: HeaderMap) -> Out {
    let org = { let s = a.lock(); auth(&s, &h)? };
    if let Some(db) = &a.db {
        let secret = {
            let s = a.lock();
            s.orgs.get(&org).map(|record| record.secret.clone()).unwrap_or_default()
        };
        let mut tx = db.begin().await
            .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not start reconciliation transaction".into()))?;
        let rows: Vec<ReconciliationRow> = sqlx::query_as(
            "select p.id, p.reference, p.amount_minor, trim(p.currency),                    i.id, i.amount_minor, i.amount_paid_minor, trim(i.currency)             from payments p             join invoices i on i.organization_id = p.organization_id and i.reference = p.reference             where p.organization_id = $1 and p.status = 'succeeded'               and p.reconciliation_status = 'unmatched' and p.invoice_id is null               and p.reference is not null and i.status <> 'void'             order by i.id, p.created_at, p.id             for update of p, i"
        ).bind(&org).fetch_all(&mut *tx).await
            .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load payments for reconciliation".into()))?;

        if !rows.is_empty() && secret.is_empty() {
            return Err(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "organisation event-signing secret is unavailable; reconciliation was not applied".into()));
        }

        let mut invoice_totals: HashMap<String, (i64, i64, String)> = HashMap::new();
        let mut payment_updates: Vec<(String, String, String, String)> = Vec::new();
        for (payment_id, reference, payment_amount, payment_currency, invoice_id, invoice_amount, invoice_paid, invoice_currency) in &rows {
            let total = invoice_totals.entry(invoice_id.clone())
                .or_insert((*invoice_amount, *invoice_paid, invoice_currency.clone()));
            let state = if payment_currency != invoice_currency {
                "exception"
            } else {
                let due = total.0.saturating_sub(total.1);
                total.1 = total.1.saturating_add(*payment_amount);
                if *payment_amount == due { "matched" }
                else if *payment_amount < due { "partial" }
                else { "overpaid" }
            };
            payment_updates.push((payment_id.clone(), invoice_id.clone(), reference.clone(), state.to_string()));
        }

        for (invoice_id, (amount, paid, _currency)) in &invoice_totals {
            // Currency mismatches are exceptions; do not alter the invoice balance.
            let has_valid_payment = payment_updates.iter().any(|(_, candidate, _, state)| candidate == invoice_id && state != "exception");
            if !has_valid_payment { continue; }
            let status = if paid == amount { "paid" } else if paid < amount { "partially_paid" } else { "overpaid" };
            sqlx::query("update invoices set amount_paid_minor = $3, status = $4, updated_at = now() where id = $1 and organization_id = $2")
                .bind(invoice_id).bind(&org).bind(paid).bind(status).execute(&mut *tx).await
                .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not update reconciled invoice".into()))?;
        }

        let mut new_events: Vec<Event> = Vec::with_capacity(payment_updates.len());
        for (payment_id, invoice_id, reference, state) in &payment_updates {
            sqlx::query("update payments set invoice_id = $3, reconciliation_status = $4, updated_at = now() where id = $1 and organization_id = $2")
                .bind(payment_id).bind(&org).bind(invoice_id).bind(state).execute(&mut *tx).await
                .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not update reconciled payment".into()))?;

            let event_type = if state == "exception" { "payment.reconciliation_exception" } else { "payment.reconciled" };
            let body = json!({
                "type": event_type,
                "created_at": now(),
                "data": { "id": payment_id, "reconciliation": state, "invoice": reference }
            }).to_string();
            let event = Event {
                id: uid("evt"), org: org.clone(), r#type: event_type.into(),
                signature: sign(&secret, &body), body: body.clone(),
            };
            let payload: Value = serde_json::from_str(&body)
                .map_err(|_| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "could not encode reconciliation event".into()))?;
            sqlx::query("insert into webhook_events (id, organization_id, event_type, payload, signature) values ($1, $2, $3, $4, $5) on conflict (id) do nothing")
                .bind(&event.id).bind(&org).bind(event_type).bind(payload).bind(&event.signature)
                .execute(&mut *tx).await
                .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not persist reconciliation event".into()))?;
            sqlx::query("insert into webhook_deliveries (id, organization_id, endpoint_id, event_id) select $1, organization_id, id, $2 from webhook_endpoints where organization_id = $3 and enabled = true and (cardinality(event_types) = 0 or $4 = any(event_types)) on conflict (endpoint_id, event_id) do nothing")
                .bind(uuid::Uuid::new_v4()).bind(&event.id).bind(&org).bind(event_type)
                .execute(&mut *tx).await
                .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not queue reconciliation event".into()))?;
            new_events.push(event);

            sqlx::query("insert into audit_logs (id, organization_id, actor_type, action, resource_type, resource_id, metadata) values ($1, $2, 'api_key', $3, 'payment', $4, $5)")
                .bind(uuid::Uuid::new_v4()).bind(&org)
                .bind(if state == "exception" { "payment.reconciliation_exception" } else { "payment.reconciled" })
                .bind(payment_id).bind(json!({ "invoice_id": invoice_id, "invoice_reference": reference, "reconciliation": state }))
                .execute(&mut *tx).await
                .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not audit payment reconciliation".into()))?;
        }

        tx.commit().await
            .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not commit reconciliation".into()))?;

        {
            let mut s = a.lock();
            for (payment_id, invoice_id, reference, state) in &payment_updates {
                if let Some(payment) = s.payments.iter_mut().find(|item| item.org == org && item.id == *payment_id) {
                    payment.invoice = Some(reference.clone());
                    payment.reconciliation = match state.as_str() {
                        "matched" => Recon::Matched,
                        "partial" => Recon::Partial,
                        "overpaid" => Recon::Overpaid,
                        "exception" => Recon::Exception,
                        _ => Recon::Unmatched,
                    };
                }
                s.touch("payment", payment_id.clone());
                if let Some((amount, paid, _)) = invoice_totals.get(invoice_id) {
                    let valid_update = payment_updates.iter().any(|(_, candidate, _, status)| candidate == invoice_id && status != "exception");
                    if valid_update {
                        if let Some(invoice) = s.invoices.iter_mut().find(|item| item.org == org && item.id == *invoice_id) {
                            invoice.paid = *paid;
                            invoice.status = if paid == amount { InvStatus::Paid } else if paid < amount { InvStatus::PartiallyPaid } else { InvStatus::Overpaid };
                        }
                    }
                }
                s.touch("invoice", invoice_id.clone());
            }
            for event in new_events {
                s.touch("event", event.id.clone());
                s.events.push(event);
            }
        }
        a.flush().await;
        return ok(StatusCode::OK, json!({ "reconciled": payment_updates.len() }));
    }

    let n = {
        let mut s = a.lock();
        rerun(&mut s, &org)
    };
    a.flush().await;
    ok(StatusCode::OK, json!({ "reconciled": n }))
}
#[derive(Deserialize)]
struct ManualMatchRequest { invoice_reference: String }

async fn h_recon_match(
    State(a): State<App>,
    h: HeaderMap,
    Path(payment_id): Path<String>,
    Json(body): Json<ManualMatchRequest>,
) -> Out {
    let org = { let s = a.lock(); auth(&s, &h)? };
    let invoice_reference = body.invoice_reference.trim();
    if invoice_reference.is_empty() || invoice_reference.len() > 120 {
        return Err(bad("a valid invoice reference of 1-120 characters is required"));
    }
    let db = a.db.as_ref().ok_or(ApiErr(
        StatusCode::SERVICE_UNAVAILABLE,
        "manual reconciliation requires PostgreSQL".into(),
    ))?;

    let mut tx = db.begin().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not start manual reconciliation".into()))?;
    let payment: Option<(String, i64, String, String)> = sqlx::query_as(
        "select status, amount_minor, trim(currency), reconciliation_status from payments where id = $1 and organization_id = $2 for update"
    ).bind(&payment_id).bind(&org).fetch_optional(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load payment".into()))?;
    let (payment_status, amount, currency, current_reconciliation) = payment
        .ok_or(ApiErr(StatusCode::NOT_FOUND, "payment not found".into()))?;
    if payment_status != "succeeded" {
        return Err(ApiErr(StatusCode::CONFLICT, "only successful payments can be manually reconciled".into()));
    }
    if current_reconciliation != "unmatched" && current_reconciliation != "exception" {
        return Err(ApiErr(StatusCode::CONFLICT, "payment is already reconciled or is not eligible for manual matching".into()));
    }

    let invoice: Option<(String, i64, i64, String, String)> = sqlx::query_as(
        "select id, amount_minor, amount_paid_minor, trim(currency), status from invoices where organization_id = $1 and reference = $2 for update"
    ).bind(&org).bind(invoice_reference).fetch_optional(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load target invoice".into()))?;
    let (invoice_id, invoice_amount, invoice_paid, invoice_currency, invoice_status) = invoice
        .ok_or(ApiErr(StatusCode::NOT_FOUND, "target invoice was not found for this organisation".into()))?;
    if invoice_status == "void" {
        return Err(ApiErr(StatusCode::CONFLICT, "a void invoice cannot receive a payment".into()));
    }
    if currency != invoice_currency {
        return Err(ApiErr(StatusCode::CONFLICT, "payment and invoice currencies do not match".into()));
    }

    let secret = {
        let s = a.lock();
        s.orgs.get(&org).map(|record| record.secret.clone()).unwrap_or_default()
    };
    if secret.is_empty() {
        return Err(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "organisation event-signing secret is unavailable; manual reconciliation was not applied".into()));
    }

    let due = invoice_amount.saturating_sub(invoice_paid);
    let total_paid = invoice_paid.saturating_add(amount);
    let reconciliation = if amount == due { "matched" } else if amount < due { "partial" } else { "overpaid" };
    let next_invoice_status = if total_paid == invoice_amount { "paid" }
        else if total_paid < invoice_amount { "partially_paid" }
        else { "overpaid" };

    sqlx::query("update invoices set amount_paid_minor = $3, status = $4, updated_at = now() where id = $1 and organization_id = $2")
        .bind(&invoice_id).bind(&org).bind(total_paid).bind(next_invoice_status)
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not update target invoice".into()))?;
    sqlx::query("update payments set invoice_id = $3, reconciliation_status = $4, updated_at = now() where id = $1 and organization_id = $2")
        .bind(&payment_id).bind(&org).bind(&invoice_id).bind(reconciliation)
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not reconcile payment".into()))?;

    let event_type = "payment.reconciled";
    let event_body = json!({
        "type": event_type,
        "created_at": now(),
        "data": {
            "id": payment_id,
            "reconciliation": reconciliation,
            "invoice": invoice_reference,
            "method": "manual"
        }
    }).to_string();
    let event = Event {
        id: uid("evt"), org: org.clone(), r#type: event_type.into(),
        signature: sign(&secret, &event_body), body: event_body.clone(),
    };
    let payload: Value = serde_json::from_str(&event_body)
        .map_err(|_| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "could not encode reconciliation event".into()))?;
    sqlx::query("insert into webhook_events (id, organization_id, event_type, payload, signature) values ($1, $2, $3, $4, $5)")
        .bind(&event.id).bind(&org).bind(event_type).bind(payload).bind(&event.signature)
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not persist reconciliation event".into()))?;
    sqlx::query("insert into webhook_deliveries (id, organization_id, endpoint_id, event_id) select $1, organization_id, id, $2 from webhook_endpoints where organization_id = $3 and enabled = true and (cardinality(event_types) = 0 or $4 = any(event_types)) on conflict (endpoint_id, event_id) do nothing")
        .bind(uuid::Uuid::new_v4()).bind(&event.id).bind(&org).bind(event_type)
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not queue reconciliation event".into()))?;
    sqlx::query("insert into audit_logs (id, organization_id, actor_type, action, resource_type, resource_id, metadata) values ($1, $2, 'api_key', 'payment.manually_reconciled', 'payment', $3, $4)")
        .bind(uuid::Uuid::new_v4()).bind(&org).bind(&payment_id)
        .bind(json!({ "invoice_id": invoice_id, "invoice_reference": invoice_reference, "reconciliation": reconciliation }))
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not audit manual reconciliation".into()))?;
    tx.commit().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not commit manual reconciliation".into()))?;

    {
        let mut s = a.lock();
        if let Some(payment) = s.payments.iter_mut().find(|item| item.org == org && item.id == payment_id) {
            payment.invoice = Some(invoice_reference.to_string());
            payment.reconciliation = match reconciliation {
                "matched" => Recon::Matched,
                "partial" => Recon::Partial,
                "overpaid" => Recon::Overpaid,
                _ => Recon::Exception,
            };
        }
        if let Some(invoice) = s.invoices.iter_mut().find(|item| item.org == org && item.id == invoice_id) {
            invoice.paid = total_paid;
            invoice.status = match next_invoice_status {
                "paid" => InvStatus::Paid,
                "partially_paid" => InvStatus::PartiallyPaid,
                _ => InvStatus::Overpaid,
            };
        }
        s.touch("payment", payment_id.clone());
        s.touch("invoice", invoice_id.clone());
        s.touch("event", event.id.clone());
        s.events.push(event);
    }
    a.flush().await;
    ok(StatusCode::OK, json!({
        "payment_id": payment_id,
        "invoice_reference": invoice_reference,
        "reconciliation": reconciliation,
        "invoice_paid_minor": total_paid,
        "invoice_status": next_invoice_status
    }))
}

fn valid_settlement_currency(value: &str) -> bool {
    value.len() == 3 && value.bytes().all(|byte| byte.is_ascii_uppercase())
}

fn valid_settlement_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes.iter().enumerate().all(|(index, byte)| {
            index == 4 || index == 7 || byte.is_ascii_digit()
        })
    {
        return false;
    }
    let (Ok(year), Ok(month), Ok(day)) = (
        value[0..4].parse::<i32>(),
        value[5..7].parse::<u32>(),
        value[8..10].parse::<u32>(),
    ) else {
        return false;
    };
    let leap_year = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap_year => 29,
        2 => 28,
        _ => return false,
    };
    day >= 1 && day <= days_in_month
}

async fn h_settlement_import(
    State(a): State<App>,
    h: HeaderMap,
    Json(body): Json<SettlementImport>,
) -> Out {
    let org = { let store = a.lock(); auth(&store, &h)? };
    let db = a.db.as_ref().ok_or(ApiErr(
        StatusCode::SERVICE_UNAVAILABLE,
        "settlement imports require PostgreSQL".into(),
    ))?;

    let provider = body.provider.trim().to_ascii_lowercase();
    if !["mpesa", "airtel", "card"].contains(&provider.as_str()) {
        return Err(bad("provider must be mpesa, airtel, or card"));
    }
    let batch_reference = body.batch_reference.trim();
    if batch_reference.is_empty() || batch_reference.len() > 120
        || batch_reference.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(bad("batch_reference must be 1-120 printable characters"));
    }
    let currency = body.currency.trim().to_ascii_uppercase();
    if !valid_settlement_currency(&currency) {
        return Err(bad("currency must be a three-letter uppercase ISO code"));
    }
    if body.items.is_empty() || body.items.len() > 1000 {
        return Err(bad("settlement import must contain 1-1000 items"));
    }
    if let Some(date) = body.settlement_date.as_deref() {
        if !valid_settlement_date(date) {
            return Err(bad("settlement_date must use YYYY-MM-DD format"));
        }
    }

    let secret = {
        let store = a.lock();
        store.orgs.get(&org).map(|record| record.secret.clone()).unwrap_or_default()
    };
    if secret.is_empty() {
        return Err(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "organisation event-signing secret is unavailable".into()));
    }

    let mut seen_references = HashSet::with_capacity(body.items.len());
    let mut gross_total = 0_i64;
    let mut fee_total = 0_i64;
    let mut net_total = 0_i64;
    let mut prepared = Vec::with_capacity(body.items.len());
    let mut matched_count = 0_i64;
    let mut unmatched_count = 0_i64;
    let mut amount_mismatch_count = 0_i64;
    let mut currency_mismatch_count = 0_i64;
    let mut ambiguous_count = 0_i64;
    let mut exception_count = 0_i64;

    let mut tx = db.begin().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not start settlement import".into()))?;
    let batch_exists: bool = sqlx::query_scalar(
        "select exists(select 1 from settlement_batches where organization_id = $1 and provider = $2 and batch_reference = $3)"
    ).bind(&org).bind(&provider).bind(batch_reference).fetch_one(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not check settlement batch".into()))?;
    if batch_exists {
        return Err(ApiErr(StatusCode::CONFLICT, "this provider settlement batch has already been imported".into()));
    }

    for item in body.items {
        let provider_reference = item.provider_reference.trim();
        if provider_reference.is_empty() || provider_reference.len() > 160
            || provider_reference.bytes().any(|byte| byte.is_ascii_control()) {
            return Err(bad("each provider_reference must be 1-160 printable characters"));
        }
        if !seen_references.insert(provider_reference.to_string()) {
            return Err(bad("a settlement batch cannot contain duplicate provider references"));
        }
        if item.gross_amount_minor <= 0 || item.fee_amount_minor < 0 || item.net_amount_minor < 0
            || item.gross_amount_minor.checked_sub(item.fee_amount_minor) != Some(item.net_amount_minor) {
            return Err(bad("each settlement item must have positive gross, non-negative fee, and net equal to gross minus fee"));
        }
        gross_total = gross_total.checked_add(item.gross_amount_minor)
            .ok_or_else(|| bad("settlement gross total exceeds the supported amount"))?;
        fee_total = fee_total.checked_add(item.fee_amount_minor)
            .ok_or_else(|| bad("settlement fee total exceeds the supported amount"))?;
        net_total = net_total.checked_add(item.net_amount_minor)
            .ok_or_else(|| bad("settlement net total exceeds the supported amount"))?;

        let item_currency = item.currency.as_deref().unwrap_or(&currency).trim().to_ascii_uppercase();
        if !valid_settlement_currency(&item_currency) {
            return Err(bad("each settlement item currency must be a three-letter uppercase ISO code"));
        }
        if item_currency != currency {
            return Err(bad("all settlement items must use the batch currency"));
        }

        let matches: Vec<SettlementPaymentMatch> = sqlx::query_as(
            "select id, amount_minor, trim(currency), status from payments \
             where organization_id = $1 and provider = $2 and provider_reference = $3 \
             for update"
        ).bind(&org).bind(&provider).bind(provider_reference).fetch_all(&mut *tx).await
            .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not match settlement item to a payment".into()))?;

        let (payment_id, status) = match matches.as_slice() {
            [] => { unmatched_count += 1; (None, "missing_payment") }
            [one] => {
                let payment_id = Some(one.0.clone());
                if one.2 != item_currency {
                    currency_mismatch_count += 1;
                    (payment_id, "currency_mismatch")
                } else if one.3 != "succeeded" {
                    exception_count += 1;
                    (payment_id, "exception")
                } else if one.1 != item.gross_amount_minor {
                    amount_mismatch_count += 1;
                    (payment_id, "amount_mismatch")
                } else {
                    matched_count += 1;
                    (payment_id, "matched")
                }
            }
            _ => { ambiguous_count += 1; (None, "ambiguous_payment") }
        };

        prepared.push(PreparedSettlementItem {
            id: uuid::Uuid::new_v4(),
            input: item,
            currency: item_currency,
            payment_id,
            status: status.into(),
        });
    }

    let batch_status = if matched_count == prepared.len() as i64 { "matched" } else { "needs_review" };
    let batch_id = uuid::Uuid::new_v4();
    sqlx::query(
        "insert into settlement_batches (id, organization_id, provider, batch_reference, currency, settlement_date, item_count, gross_amount_minor, fee_amount_minor, net_amount_minor, status) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)"
    ).bind(batch_id).bind(&org).bind(&provider).bind(batch_reference).bind(&currency)
        .bind(body.settlement_date.as_deref()).bind(prepared.len() as i32)
        .bind(gross_total).bind(fee_total).bind(net_total).bind(batch_status)
        .execute(&mut *tx).await.map_err(|error| {
            if error.as_database_error().is_some_and(|database| database.code().as_deref() == Some("23505")) {
                ApiErr(StatusCode::CONFLICT, "settlement batch or provider references have already been imported".into())
            } else {
                ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not save settlement batch".into())
            }
        })?;

    for item in &prepared {
        sqlx::query(
            "insert into settlement_items (id, organization_id, batch_id, provider, payment_id, provider_reference, gross_amount_minor, fee_amount_minor, net_amount_minor, currency, match_status) \
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)"
        ).bind(item.id).bind(&org).bind(batch_id).bind(&provider).bind(&item.payment_id)
            .bind(item.input.provider_reference.trim()).bind(item.input.gross_amount_minor)
            .bind(item.input.fee_amount_minor).bind(item.input.net_amount_minor)
            .bind(&item.currency).bind(&item.status)
            .execute(&mut *tx).await.map_err(|error| {
                if error.as_database_error().is_some_and(|database| database.code().as_deref() == Some("23505")) {
                    ApiErr(StatusCode::CONFLICT, "a provider transaction has already been included in another settlement batch".into())
                } else {
                    ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not save settlement item".into())
                }
            })?;
    }

    let event_type = "settlement.batch.imported";
    let event_body = json!({
        "type": event_type,
        "created_at": now(),
        "data": {
            "batch_id": batch_id.to_string(),
            "provider": provider,
            "batch_reference": batch_reference,
            "currency": currency,
            "item_count": prepared.len(),
            "gross_amount_minor": gross_total,
            "fee_amount_minor": fee_total,
            "net_amount_minor": net_total,
            "status": batch_status,
            "matched": matched_count,
            "missing_payment": unmatched_count,
            "amount_mismatch": amount_mismatch_count,
            "currency_mismatch": currency_mismatch_count,
            "ambiguous_payment": ambiguous_count,
            "exception": exception_count
        }
    }).to_string();
    let event = Event {
        id: uid("evt"), org: org.clone(), r#type: event_type.into(),
        signature: sign(&secret, &event_body), body: event_body.clone(),
    };
    let payload: Value = serde_json::from_str(&event_body)
        .map_err(|_| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "could not encode settlement event".into()))?;
    sqlx::query("insert into webhook_events (id, organization_id, event_type, payload, signature) values ($1, $2, $3, $4, $5)")
        .bind(&event.id).bind(&org).bind(event_type).bind(payload).bind(&event.signature)
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not persist settlement event".into()))?;
    sqlx::query("insert into webhook_deliveries (id, organization_id, endpoint_id, event_id) select $1, organization_id, id, $2 from webhook_endpoints where organization_id = $3 and enabled = true and (cardinality(event_types) = 0 or $4 = any(event_types)) on conflict (endpoint_id, event_id) do nothing")
        .bind(uuid::Uuid::new_v4()).bind(&event.id).bind(&org).bind(event_type)
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not queue settlement event".into()))?;
    sqlx::query("insert into audit_logs (id, organization_id, actor_type, action, resource_type, resource_id, metadata) values ($1, $2, 'api_key', 'settlement.batch.imported', 'settlement_batch', $3, $4)")
        .bind(uuid::Uuid::new_v4()).bind(&org).bind(batch_id.to_string())
        .bind(json!({ "provider": provider, "batch_reference": batch_reference, "item_count": prepared.len(), "status": batch_status, "gross_amount_minor": gross_total, "fee_amount_minor": fee_total, "net_amount_minor": net_total }))
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not audit settlement import".into()))?;

    tx.commit().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not commit settlement import".into()))?;

    {
        let mut store = a.lock();
        store.touch("event", event.id.clone());
        store.events.push(event);
    }
    a.flush().await;

    ok(StatusCode::CREATED, json!({
        "id": batch_id.to_string(),
        "provider": provider,
        "batch_reference": batch_reference,
        "currency": currency,
        "item_count": prepared.len(),
        "gross_amount_minor": gross_total,
        "fee_amount_minor": fee_total,
        "net_amount_minor": net_total,
        "status": batch_status,
        "matched": matched_count,
        "missing_payment": unmatched_count,
        "amount_mismatch": amount_mismatch_count,
        "currency_mismatch": currency_mismatch_count,
        "ambiguous_payment": ambiguous_count,
        "exception": exception_count
    }))
}

async fn h_settlements(State(a): State<App>, h: HeaderMap) -> Out {
    let org = { let store = a.lock(); auth(&store, &h)? };
    let db = a.db.as_ref().ok_or(ApiErr(
        StatusCode::SERVICE_UNAVAILABLE,
        "settlement history requires PostgreSQL".into(),
    ))?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object(            'id', b.id, 'provider', b.provider, 'batch_reference', b.batch_reference,            'currency', trim(b.currency), 'settlement_date', b.settlement_date,            'item_count', b.item_count, 'gross_amount_minor', b.gross_amount_minor,            'fee_amount_minor', b.fee_amount_minor, 'net_amount_minor', b.net_amount_minor,            'status', b.status, 'created_at', b.created_at,            'matched_count', count(*) filter (where i.match_status = 'matched'),            'review_count', count(*) filter (where i.match_status <> 'matched')         ) from settlement_batches b join settlement_items i           on i.batch_id = b.id and i.organization_id = b.organization_id         where b.organization_id = $1         group by b.id order by b.created_at desc limit 100"
    ).bind(&org).fetch_all(db).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load settlement batches".into()))?;
    ok(StatusCode::OK, rows)
}

async fn h_settlement_manual_match(
    State(a): State<App>,
    h: HeaderMap,
    Path((batch_id, item_id)): Path<(String, String)>,
    Json(body): Json<ManualSettlementMatch>,
) -> Out {
    let org = { let store = a.lock(); auth(&store, &h)? };
    let db = a.db.as_ref().ok_or(ApiErr(
        StatusCode::SERVICE_UNAVAILABLE,
        "manual settlement matching requires PostgreSQL".into(),
    ))?;
    let batch_id = uuid::Uuid::parse_str(&batch_id)
        .map_err(|_| ApiErr(StatusCode::NOT_FOUND, "settlement batch not found".into()))?;
    let item_id = uuid::Uuid::parse_str(&item_id)
        .map_err(|_| ApiErr(StatusCode::NOT_FOUND, "settlement item not found".into()))?;
    let payment_id = body.payment_id.trim();
    let reason = body.reason.trim();
    if payment_id.is_empty() || payment_id.len() > 160 {
        return Err(bad("payment_id must be 1-160 characters"));
    }
    if reason.len() < 6 || reason.len() > 500 || reason.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(bad("reason must be 6-500 printable characters"));
    }
    let secret = {
        let store = a.lock();
        store.orgs.get(&org).map(|record| record.secret.clone()).unwrap_or_default()
    };
    if secret.is_empty() {
        return Err(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "organisation event-signing secret is unavailable".into()));
    }

    let mut tx = db.begin().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not start manual settlement match".into()))?;
    let batch: Option<(String, String)> = sqlx::query_as(
        "select provider, trim(currency) from settlement_batches where id = $1 and organization_id = $2 for update"
    ).bind(batch_id).bind(&org).fetch_optional(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load settlement batch".into()))?;
    let (batch_provider, batch_currency) = batch
        .ok_or(ApiErr(StatusCode::NOT_FOUND, "settlement batch not found".into()))?;

    let item: Option<(String, String, i64, String, String)> = sqlx::query_as(
        "select provider, provider_reference, gross_amount_minor, trim(currency), match_status \
         from settlement_items where id = $1 and batch_id = $2 and organization_id = $3 for update"
    ).bind(item_id).bind(batch_id).bind(&org).fetch_optional(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load settlement item".into()))?;
    let (item_provider, provider_reference, gross_amount, item_currency, match_status) = item
        .ok_or(ApiErr(StatusCode::NOT_FOUND, "settlement item not found".into()))?;
    if match_status == "matched" {
        return Err(ApiErr(StatusCode::CONFLICT, "settlement item is already matched".into()));
    }

    let payment: Option<(String, i64, String, String)> = sqlx::query_as(
        "select provider, amount_minor, trim(currency), status from payments \
         where id = $1 and organization_id = $2 for update"
    ).bind(payment_id).bind(&org).fetch_optional(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load selected payment".into()))?;
    let (payment_provider, payment_amount, payment_currency, payment_status) = payment
        .ok_or(ApiErr(StatusCode::NOT_FOUND, "selected payment not found for this organisation".into()))?;
    if payment_status != "succeeded" {
        return Err(ApiErr(StatusCode::CONFLICT, "only successful payments can be linked to a settlement item".into()));
    }
    if payment_provider != batch_provider || payment_provider != item_provider {
        return Err(ApiErr(StatusCode::CONFLICT, "payment and settlement provider do not match".into()));
    }
    if payment_currency != batch_currency || payment_currency != item_currency {
        return Err(ApiErr(StatusCode::CONFLICT, "payment, batch, and settlement item currencies do not match".into()));
    }
    if payment_amount != gross_amount {
        return Err(ApiErr(StatusCode::CONFLICT, "payment amount does not match settlement gross amount".into()));
    }
    let already_linked: bool = sqlx::query_scalar(
        "select exists(select 1 from settlement_items where organization_id = $1 and payment_id = $2 and match_status = 'matched' and id <> $3)"
    ).bind(&org).bind(payment_id).bind(item_id).fetch_one(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not check existing settlement links".into()))?;
    if already_linked {
        return Err(ApiErr(StatusCode::CONFLICT, "payment is already linked to another settlement item".into()));
    }

    sqlx::query("update settlement_items set payment_id = $3, match_status = 'matched' where id = $1 and organization_id = $2")
        .bind(item_id).bind(&org).bind(payment_id).execute(&mut *tx).await
        .map_err(|error| {
            if error.as_database_error().is_some_and(|database| database.code().as_deref() == Some("23505")) {
                ApiErr(StatusCode::CONFLICT, "payment is already linked to another matched settlement line".into())
            } else {
                ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not save manual settlement match".into())
            }
        })?;
    let review_count: i64 = sqlx::query_scalar(
        "select count(*) from settlement_items where batch_id = $1 and organization_id = $2 and match_status <> 'matched'"
    ).bind(batch_id).bind(&org).fetch_one(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not summarize settlement batch".into()))?;
    let matched_count: i64 = sqlx::query_scalar(
        "select count(*) from settlement_items where batch_id = $1 and organization_id = $2 and match_status = 'matched'"
    ).bind(batch_id).bind(&org).fetch_one(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not summarize settlement batch".into()))?;
    let batch_status = if review_count == 0 { "matched" } else { "needs_review" };
    sqlx::query("update settlement_batches set status = $3 where id = $1 and organization_id = $2")
        .bind(batch_id).bind(&org).bind(batch_status).execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not update settlement batch status".into()))?;

    let event_type = "settlement.item.manually_matched";
    let event_body = json!({
        "type": event_type,
        "created_at": now(),
        "data": {
            "batch_id": batch_id.to_string(),
            "item_id": item_id.to_string(),
            "payment_id": payment_id,
            "provider_reference": provider_reference,
            "reason": reason,
            "matched_count": matched_count,
            "review_count": review_count,
            "batch_status": batch_status
        }
    }).to_string();
    let event = Event {
        id: uid("evt"), org: org.clone(), r#type: event_type.into(),
        signature: sign(&secret, &event_body), body: event_body.clone(),
    };
    let payload: Value = serde_json::from_str(&event_body)
        .map_err(|_| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "could not encode manual settlement event".into()))?;
    sqlx::query("insert into webhook_events (id, organization_id, event_type, payload, signature) values ($1, $2, $3, $4, $5)")
        .bind(&event.id).bind(&org).bind(event_type).bind(payload).bind(&event.signature)
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not persist manual settlement event".into()))?;
    sqlx::query("insert into webhook_deliveries (id, organization_id, endpoint_id, event_id) select $1, organization_id, id, $2 from webhook_endpoints where organization_id = $3 and enabled = true and (cardinality(event_types) = 0 or $4 = any(event_types)) on conflict (endpoint_id, event_id) do nothing")
        .bind(uuid::Uuid::new_v4()).bind(&event.id).bind(&org).bind(event_type)
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not queue manual settlement event".into()))?;
    sqlx::query("insert into audit_logs (id, organization_id, actor_type, action, resource_type, resource_id, metadata) values ($1, $2, 'api_key', 'settlement.item.manually_matched', 'settlement_item', $3, $4)")
        .bind(uuid::Uuid::new_v4()).bind(&org).bind(item_id.to_string())
        .bind(json!({
            "batch_id": batch_id.to_string(),
            "payment_id": payment_id,
            "provider_reference": provider_reference,
            "reason": reason
        }))
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not audit manual settlement match".into()))?;

    tx.commit().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not commit manual settlement match".into()))?;
    {
        let mut store = a.lock();
        store.touch("event", event.id.clone());
        store.events.push(event);
    }
    a.flush().await;
    ok(StatusCode::OK, json!({
        "batch_id": batch_id.to_string(),
        "item_id": item_id.to_string(),
        "payment_id": payment_id,
        "matched_count": matched_count,
        "review_count": review_count,
        "status": batch_status
    }))
}

async fn h_settlement_reprocess(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Out {
    let org = { let store = a.lock(); auth(&store, &h)? };
    let db = a.db.as_ref().ok_or(ApiErr(
        StatusCode::SERVICE_UNAVAILABLE,
        "settlement reprocessing requires PostgreSQL".into(),
    ))?;
    let batch_id = uuid::Uuid::parse_str(&id)
        .map_err(|_| ApiErr(StatusCode::NOT_FOUND, "settlement batch not found".into()))?;
    let secret = {
        let store = a.lock();
        store.orgs.get(&org).map(|record| record.secret.clone()).unwrap_or_default()
    };
    if secret.is_empty() {
        return Err(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "organisation event-signing secret is unavailable".into()));
    }

    let mut tx = db.begin().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not start settlement reprocessing".into()))?;
    let batch: Option<(String, String, String)> = sqlx::query_as(
        "select provider, batch_reference, trim(currency) from settlement_batches where id = $1 and organization_id = $2 for update"
    ).bind(batch_id).bind(&org).fetch_optional(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load settlement batch".into()))?;
    let (provider, batch_reference, batch_currency) = batch
        .ok_or(ApiErr(StatusCode::NOT_FOUND, "settlement batch not found".into()))?;

    let rows: Vec<SettlementReprocessRow> = sqlx::query_as(
        "select id, provider, provider_reference, gross_amount_minor, trim(currency) \
         from settlement_items where batch_id = $1 and organization_id = $2 \
           and match_status <> 'matched' order by created_at, id for update"
    ).bind(batch_id).bind(&org).fetch_all(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load settlement review items".into()))?;

    let mut newly_matched = 0_i64;
    let mut still_missing = 0_i64;
    let mut amount_mismatches = 0_i64;
    let mut currency_mismatches = 0_i64;
    let mut ambiguous = 0_i64;
    let mut exceptions = 0_i64;

    for (item_id, item_provider, provider_reference, gross_amount, item_currency) in &rows {
        let matches: Vec<SettlementPaymentMatch> = sqlx::query_as(
            "select id, amount_minor, trim(currency), status from payments \
             where organization_id = $1 and provider = $2 and provider_reference = $3 \
             for update"
        ).bind(&org).bind(item_provider).bind(provider_reference)
            .fetch_all(&mut *tx).await
            .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not recheck settlement payment".into()))?;

        let (payment_id, status) = if item_currency.as_str() != batch_currency.as_str() {
            currency_mismatches += 1;
            (None, "currency_mismatch")
        } else {
            match matches.as_slice() {
                [] => { still_missing += 1; (None, "missing_payment") }
                [one] if one.2.as_str() != item_currency.as_str() => { currency_mismatches += 1; (Some(one.0.clone()), "currency_mismatch") }
                [one] if one.3 != "succeeded" => { exceptions += 1; (Some(one.0.clone()), "exception") }
                [one] if one.1 != *gross_amount => { amount_mismatches += 1; (Some(one.0.clone()), "amount_mismatch") }
                [one] => { newly_matched += 1; (Some(one.0.clone()), "matched") }
                _ => { ambiguous += 1; (None, "ambiguous_payment") }
            }
        };

        sqlx::query(
            "update settlement_items set payment_id = $3, match_status = $4 \
             where id = $1 and organization_id = $2"
        ).bind(item_id).bind(&org).bind(payment_id).bind(status)
            .execute(&mut *tx).await
            .map_err(|error| {
                if error.as_database_error().is_some_and(|database| database.code().as_deref() == Some("23505")) {
                    ApiErr(StatusCode::CONFLICT, "payment is already linked to another matched settlement line".into())
                } else {
                    ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not update settlement match result".into())
                }
            })?;
    }

    let review_count: i64 = sqlx::query_scalar(
        "select count(*) from settlement_items where batch_id = $1 and organization_id = $2 and match_status <> 'matched'"
    ).bind(batch_id).bind(&org).fetch_one(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not summarize settlement batch".into()))?;
    let matched_count: i64 = sqlx::query_scalar(
        "select count(*) from settlement_items where batch_id = $1 and organization_id = $2 and match_status = 'matched'"
    ).bind(batch_id).bind(&org).fetch_one(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not summarize settlement batch".into()))?;
    let batch_status = if review_count == 0 { "matched" } else { "needs_review" };
    sqlx::query("update settlement_batches set status = $3 where id = $1 and organization_id = $2")
        .bind(batch_id).bind(&org).bind(batch_status).execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not update settlement batch status".into()))?;

    let event_type = "settlement.batch.reprocessed";
    let event_body = json!({
        "type": event_type,
        "created_at": now(),
        "data": {
            "batch_id": batch_id.to_string(),
            "provider": provider,
            "batch_reference": batch_reference,
            "rechecked_items": rows.len(),
            "newly_matched": newly_matched,
            "still_missing": still_missing,
            "amount_mismatch": amount_mismatches,
            "currency_mismatch": currency_mismatches,
            "ambiguous_payment": ambiguous,
            "exception": exceptions,
            "matched_total": matched_count,
            "review_total": review_count,
            "status": batch_status
        }
    }).to_string();
    let event = Event {
        id: uid("evt"), org: org.clone(), r#type: event_type.into(),
        signature: sign(&secret, &event_body), body: event_body.clone(),
    };
    let payload: Value = serde_json::from_str(&event_body)
        .map_err(|_| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "could not encode settlement reprocessing event".into()))?;
    sqlx::query("insert into webhook_events (id, organization_id, event_type, payload, signature) values ($1, $2, $3, $4, $5)")
        .bind(&event.id).bind(&org).bind(event_type).bind(payload).bind(&event.signature)
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not persist settlement reprocessing event".into()))?;
    sqlx::query("insert into webhook_deliveries (id, organization_id, endpoint_id, event_id) select $1, organization_id, id, $2 from webhook_endpoints where organization_id = $3 and enabled = true and (cardinality(event_types) = 0 or $4 = any(event_types)) on conflict (endpoint_id, event_id) do nothing")
        .bind(uuid::Uuid::new_v4()).bind(&event.id).bind(&org).bind(event_type)
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not queue settlement reprocessing event".into()))?;
    sqlx::query("insert into audit_logs (id, organization_id, actor_type, action, resource_type, resource_id, metadata) values ($1, $2, 'api_key', 'settlement.batch.reprocessed', 'settlement_batch', $3, $4)")
        .bind(uuid::Uuid::new_v4()).bind(&org).bind(batch_id.to_string())
        .bind(json!({
            "rechecked_items": rows.len(), "newly_matched": newly_matched,
            "still_missing": still_missing, "amount_mismatch": amount_mismatches,
            "currency_mismatch": currency_mismatches, "ambiguous_payment": ambiguous,
            "exception": exceptions, "matched_total": matched_count,
            "review_total": review_count, "status": batch_status
        }))
        .execute(&mut *tx).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not audit settlement reprocessing".into()))?;

    tx.commit().await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not commit settlement reprocessing".into()))?;
    {
        let mut store = a.lock();
        store.touch("event", event.id.clone());
        store.events.push(event);
    }
    a.flush().await;
    ok(StatusCode::OK, json!({
        "id": batch_id.to_string(),
        "rechecked_items": rows.len(),
        "newly_matched": newly_matched,
        "matched_count": matched_count,
        "review_count": review_count,
        "status": batch_status
    }))
}

async fn h_settlement_get(State(a): State<App>, h: HeaderMap, Path(id): Path<String>) -> Out {
    let org = { let store = a.lock(); auth(&store, &h)? };
    let db = a.db.as_ref().ok_or(ApiErr(
        StatusCode::SERVICE_UNAVAILABLE,
        "settlement details require PostgreSQL".into(),
    ))?;
    let batch_id = uuid::Uuid::parse_str(&id)
        .map_err(|_| ApiErr(StatusCode::NOT_FOUND, "settlement batch not found".into()))?;
    let batch: Option<Value> = sqlx::query_scalar(
        "select jsonb_build_object(            'id', id, 'provider', provider, 'batch_reference', batch_reference,            'currency', trim(currency), 'settlement_date', settlement_date,            'item_count', item_count, 'gross_amount_minor', gross_amount_minor,            'fee_amount_minor', fee_amount_minor, 'net_amount_minor', net_amount_minor,            'status', status, 'created_at', created_at         ) from settlement_batches where id = $1 and organization_id = $2"
    ).bind(batch_id).bind(&org).fetch_optional(db).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load settlement batch".into()))?;
    let batch = batch.ok_or(ApiErr(StatusCode::NOT_FOUND, "settlement batch not found".into()))?;
    let items: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object(            'id', id, 'payment_id', payment_id, 'provider_reference', provider_reference,            'gross_amount_minor', gross_amount_minor, 'fee_amount_minor', fee_amount_minor,            'net_amount_minor', net_amount_minor, 'currency', trim(currency),            'match_status', match_status, 'created_at', created_at         ) from settlement_items where organization_id = $1 and batch_id = $2         order by created_at, id"
    ).bind(&org).bind(batch_id).fetch_all(db).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load settlement items".into()))?;
    ok(StatusCode::OK, json!({ "batch": batch, "items": items }))
}

async fn h_events(State(a): State<App>, h: HeaderMap) -> Out {
    let s = a.lock();
    let org = auth(&s, &h)?;
    ok(StatusCode::OK, s.events.iter().filter(|e| e.org == org).collect::<Vec<_>>())
}

async fn h_audit_logs(State(a): State<App>, h: HeaderMap) -> Out {
    let org = { let s = a.lock(); auth(&s, &h)? };
    let db = a.db.as_ref().ok_or(ApiErr(
        StatusCode::SERVICE_UNAVAILABLE,
        "audit history requires PostgreSQL".into(),
    ))?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object(            'id', id, 'actor_type', actor_type, 'actor_id', actor_id,            'action', action, 'resource_type', resource_type,            'resource_id', resource_id, 'metadata', metadata, 'created_at', created_at         ) from audit_logs where organization_id = $1         order by created_at desc, id desc limit 100"
    ).bind(org).fetch_all(db).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not load audit history".into()))?;
    ok(StatusCode::OK, rows)
}

async fn take_rate_limit_token(db: &PgPool, key_hash: &str, limit: i32) -> Result<bool, sqlx::Error> {
    let request_count: i32 = sqlx::query_scalar(
        "insert into api_rate_limits (key_hash, window_started_at, request_count) \
         values ($1, date_trunc('minute', now()), 1) \
         on conflict (key_hash) do update set \
           window_started_at = case \
             when api_rate_limits.window_started_at < date_trunc('minute', now()) \
             then date_trunc('minute', now()) else api_rate_limits.window_started_at end, \
           request_count = case \
             when api_rate_limits.window_started_at < date_trunc('minute', now()) \
             then 1 else api_rate_limits.request_count + 1 end, \
           updated_at = now() \
         returning request_count"
    ).bind(key_hash).fetch_one(db).await?;
    Ok(request_count <= limit)
}

fn rate_limit_response() -> Response {
    let mut response = ApiErr(
        StatusCode::TOO_MANY_REQUESTS,
        "API key request limit exceeded; retry after the current minute window".into(),
    ).into_response();
    response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
    response
}

async fn db_api_key_guard(
    State(a): State<App>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let path = req.uri().path();
    if req.method() == Method::OPTIONS || path == "/health" || path == "/v1/organizations" {
        return next.run(req).await;
    }

    let Some(db) = &a.db else {
        return next.run(req).await;
    };
    let Some(token) = req.headers().get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
    else {
        return ApiErr(StatusCode::UNAUTHORIZED, "missing bearer API key".into()).into_response();
    };
    let key_hash = hash(token);
    let key_record: Option<(String, Vec<String>)> = match sqlx::query_as(
        "select organization_id, scopes from api_keys where key_hash = $1 and revoked_at is null"
    ).bind(&key_hash).fetch_optional(db).await {
        Ok(record) => record,
        Err(error) => {
            eprintln!("API key lookup failed: {error}");
            return ApiErr(StatusCode::SERVICE_UNAVAILABLE, "authentication store unavailable".into()).into_response();
        }
    };
    let Some((org, scopes)) = key_record else {
        return ApiErr(StatusCode::UNAUTHORIZED, "invalid or revoked API key".into()).into_response();
    };
    if !scope_allows(&scopes, required_scope(req.method(), path)) {
        return ApiErr(StatusCode::FORBIDDEN, "API key does not have permission for this operation".into()).into_response();
    }

    let configured_limit = std::env::var("PAYNEXA_RATE_LIMIT_PER_MINUTE")
        .ok()
        .and_then(|value| value.parse::<i32>().ok())
        .unwrap_or(120)
        .clamp(1, 10_000);
    match take_rate_limit_token(db, &key_hash, configured_limit).await {
        Ok(true) => {}
        Ok(false) => return rate_limit_response(),
        Err(error) => {
            eprintln!("API rate limit check failed: {error}");
            return ApiErr(StatusCode::SERVICE_UNAVAILABLE, "request protection store unavailable".into()).into_response();
        }
    }

    // Keep last-used metadata useful without writing on every API request.
    if let Err(error) = sqlx::query(
        "update api_keys set last_used_at = now() where key_hash = $1 and (last_used_at is null or last_used_at < now() - interval '5 minutes')"
    ).bind(&key_hash).execute(db).await {
        eprintln!("API key last-used update failed: {error}");
    }
    // Populate the local read-through cache so existing handlers can continue
    // using the same tenant-authentication helper. PostgreSQL remains authoritative.
    a.lock().keys.insert(key_hash, org);
    next.run(req).await
}

fn router(app: App) -> Router {
    // Browser access is disabled by default. Configure a comma-separated exact-origin
    // allowlist (for example https://paynexa-dashboard.onrender.com) in production.
    let allowed_origins: Vec<HeaderValue> = std::env::var("CORS_ALLOWED_ORIGINS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|origin| {
            let value = origin.trim();
            if value.is_empty() { None } else { HeaderValue::from_str(value).ok() }
        })
        .collect();
    Router::new()
        .route("/health", get(|| async { Json(json!({ "status": "ok" })) }))
        .route("/v1/organizations", post(h_org))
        .route("/v1/api-keys", get(h_api_keys).post(h_api_key_create))
        .route("/v1/api-keys/:id/rotate", post(h_api_key_rotate))
        .route("/v1/api-keys/:id", delete(h_api_key_revoke))
        .route("/v1/providers", get(h_providers))
        .route("/v1/providers/:id/health", post(h_health))
        .route("/v1/invoices", post(h_inv_new).get(h_inv_list))
        .route("/v1/payments", post(h_pay).get(h_pay_list))
        .route("/v1/payments/:id", get(h_pay_get))
        .route("/v1/reconciliation", get(h_recon))
        .route("/v1/idempotency/unknown", get(h_unknown_idempotency))
        .route("/v1/reconciliation/run", post(h_recon_run))
        .route("/v1/reconciliation/:id/match", post(h_recon_match))
        .route("/v1/settlements", get(h_settlements).post(h_settlement_import))
        .route("/v1/settlements/:id/items/:item_id/match", post(h_settlement_manual_match))
        .route("/v1/settlements/:id/reprocess", post(h_settlement_reprocess))
        .route("/v1/settlements/:id", get(h_settlement_get))
        .route("/v1/events", get(h_events))
        .route("/v1/audit-logs", get(h_audit_logs))
        .route("/v1/webhooks", get(h_webhook_list).post(h_webhook_create))
        .route("/v1/webhooks/:id/deliveries", get(h_webhook_deliveries))
        .route("/v1/webhooks/:id/rotate-secret", post(h_webhook_rotate_secret))
        .route("/v1/webhooks/:id", patch(h_webhook_update).delete(h_webhook_delete))
        .layer(middleware::from_fn_with_state(app.clone(), db_api_key_guard))
        .layer(CorsLayer::new()
            .allow_origin(allowed_origins)
            .allow_methods([Method::GET, Method::POST, Method::PATCH, Method::DELETE, Method::OPTIONS])
            .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE, HeaderName::from_static("idempotency-key"), HeaderName::from_static("x-paynexa-signup-token")]))
        .with_state(app)
}

#[tokio::main]
async fn main() {
    let db = match std::env::var("DATABASE_URL") {
        Ok(url) => {
            let pool = PgPoolOptions::new().max_connections(5).connect(&url).await.expect("connect to DATABASE_URL");
            sqlx::migrate!().run(&pool).await.expect("run migrations");
            Some(pool)
        }
        Err(_) => { eprintln!("DATABASE_URL not set: running in memory, data is lost on restart"); None }
    };
    let store = match &db { Some(p) => load(p).await.expect("load state"), None => Store::default() };
    let port = std::env::var("PORT").unwrap_or_else(|_| "8080".into());
    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}")).await.unwrap();
    println!("PayNexa API listening on :{port}");
    axum::serve(listener, router(App { store: Arc::new(Mutex::new(store)), db })).await.unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup() -> (Store, String) {
        let mut s = Store::default();
        let (org, _, _) = create_org(&mut s, "Test SACCO");
        (s, org)
    }
    fn req(amount: i64, reference: Option<&str>, phone: &str) -> PayReq {
        PayReq { amount, currency: "KES".into(), reference: reference.map(String::from), phone: Some(phone.into()), routing: Routing::default() }
    }
    fn invoice(s: &mut Store, org: &str, r: &str, amt: i64) {
        s.invoices.push(Invoice { id: uid("inv"), org: org.into(), reference: r.into(), customer: String::new(), amount: amt, paid: 0, status: InvStatus::Open });
    }

    #[test]
    fn unknown_provider_metadata_keeps_only_safe_attempt_context() {
        let successful = Payment {
            id: "pay_test".into(),
            org: "org_test".into(),
            amount: 25000,
            currency: "KES".into(),
            reference: Some("ORDER-1001".into()),
            provider: Some("mpesa".into()),
            status: "succeeded".into(),
            attempts: vec![
                Attempt { provider: "airtel".into(), ok: false, message: "provider unavailable".into() },
                Attempt { provider: "mpesa".into(), ok: true, message: "MPESA-SANDBOX-123".into() },
            ],
            reconciliation: Recon::Unmatched,
            invoice: None,
            created_at: 1,
        };
        let (provider, reference, count) = unknown_provider_metadata(&successful);
        assert_eq!(provider.as_deref(), Some("mpesa"));
        assert_eq!(reference.as_deref(), Some("MPESA-SANDBOX-123"));
        assert_eq!(count, 2);

        let failed = Payment {
            provider: None,
            status: "failed".into(),
            attempts: vec![Attempt { provider: "airtel".into(), ok: false, message: "declined".into() }],
            ..successful
        };
        let (provider, reference, count) = unknown_provider_metadata(&failed);
        assert_eq!(provider.as_deref(), Some("airtel"));
        assert_eq!(reference, None);
        assert_eq!(count, 1);
    }

    #[test]
    fn signup_token_comparison_requires_an_exact_match() {
        assert!(constant_time_equal(b"invite-token-value", b"invite-token-value"));
        assert!(!constant_time_equal(b"invite-token-value", b"invite-token-valuF"));
        assert!(!constant_time_equal(b"short", b"longer"));
    }

    #[test]
    fn api_key_scopes_follow_http_method_and_route() {
        assert_eq!(required_scope(&Method::GET, "/v1/payments"), Some("payments:read"));
        assert_eq!(required_scope(&Method::POST, "/v1/payments"), Some("payments:write"));
        assert_eq!(required_scope(&Method::POST, "/v1/api-keys/abc/rotate"), Some("api_keys:write"));
        assert_eq!(required_scope(&Method::GET, "/v1/webhooks/abc/deliveries"), Some("webhooks:read"));
        assert_eq!(required_scope(&Method::GET, "/v1/audit-logs"), Some("audit_logs:read"));
        assert_eq!(required_scope(&Method::GET, "/v1/settlements"), Some("settlements:read"));
        assert_eq!(required_scope(&Method::POST, "/v1/settlements/import"), Some("settlements:write"));
        assert_eq!(required_scope(&Method::POST, "/v1/settlements/abc/reprocess"), Some("settlements:write"));
        assert_eq!(required_scope(&Method::POST, "/v1/reconciliation/pay_123/match"), Some("reconciliation:write"));
        assert_eq!(required_scope(&Method::POST, "/v1/audit-logs"), None);
        assert_eq!(required_scope(&Method::GET, "/v1/idempotency/unknown"), Some("reconciliation:read"));
        assert_eq!(required_scope(&Method::DELETE, "/v1/webhooks/abc"), Some("webhooks:write"));

        let read_only = vec!["payments:read".to_string()];
        assert!(scope_allows(&read_only, Some("payments:read")));
        assert!(!scope_allows(&read_only, Some("payments:write")));
        assert!(scope_allows(&["*".to_string()], Some("webhooks:write")));
        assert!(!scope_allows(&read_only, None));
        assert!(scope_allows(&["*".to_string()], None));
    }

    #[test]
    fn api_key_scope_validation_rejects_unknown_or_conflicting_scopes() {
        assert!(normalise_scopes(&["payments:read".into()]).is_ok());
        assert!(normalise_scopes(&["audit_logs:read".into()]).is_ok());
        assert!(normalise_scopes(&["settlements:read".into()]).is_ok());
        assert!(normalise_scopes(&["settlements:write".into()]).is_ok());
        assert_eq!(normalise_scopes(&[]).unwrap(), vec!["*".to_string()]);
        assert!(normalise_scopes(&["unknown:scope".into()]).is_err());
        assert!(normalise_scopes(&["*".into(), "payments:read".into()]).is_err());
        assert!(normalise_scopes(&["payments:read".into(), "payments:read".into()]).is_err());
    }

    #[tokio::test]
    async fn postgres_audit_history_is_tenant_scoped() {
        let Ok(database_url) = std::env::var("DATABASE_URL") else {
            return;
        };
        let db = PgPoolOptions::new().max_connections(1).connect(&database_url).await.unwrap();
        sqlx::migrate!().run(&db).await.unwrap();

        let org_one = format!("audit-test-{}", uuid::Uuid::new_v4());
        let org_two = format!("audit-test-{}", uuid::Uuid::new_v4());
        sqlx::query("insert into organizations (id, name) values ($1, 'Audit tenant one'), ($2, 'Audit tenant two')")
            .bind(&org_one).bind(&org_two).execute(&db).await.unwrap();
        sqlx::query("insert into audit_logs (id, organization_id, actor_type, action, resource_type, resource_id, metadata) values ($1, $2, 'api_key', 'audit.test.visible', 'test', 'one', '{}'::jsonb), ($3, $4, 'api_key', 'audit.test.hidden', 'test', 'two', '{}'::jsonb)")
            .bind(uuid::Uuid::new_v4()).bind(&org_one)
            .bind(uuid::Uuid::new_v4()).bind(&org_two)
            .execute(&db).await.unwrap();

        let token = "nc_test_audit_scope_test";
        let mut store = Store::default();
        store.keys.insert(hash(token), org_one.clone());
        let app = App { store: Arc::new(Mutex::new(store)), db: Some(db.clone()) };
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {token}")).unwrap());

        let (status, Json(body)) = h_audit_logs(State(app), headers).await.unwrap();
        assert_eq!(status, StatusCode::OK);
        let rows = body.as_array().expect("audit response should be an array");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["action"], "audit.test.visible");
        assert_ne!(rows[0]["action"], "audit.test.hidden");

        sqlx::query("delete from organizations where id in ($1, $2)")
            .bind(&org_one).bind(&org_two).execute(&db).await.unwrap();
    }

    #[tokio::test]
    async fn postgres_financial_reads_are_tenant_scoped_and_durable() {
        let Ok(database_url) = std::env::var("DATABASE_URL") else {
            return;
        };
        let db = PgPoolOptions::new().max_connections(1).connect(&database_url).await.unwrap();
        sqlx::migrate!().run(&db).await.unwrap();

        let org_one = format!("read-test-{}", uuid::Uuid::new_v4());
        let org_two = format!("read-test-{}", uuid::Uuid::new_v4());
        let invoice_one = format!("inv-read-{}", uuid::Uuid::new_v4());
        let invoice_two = format!("inv-read-{}", uuid::Uuid::new_v4());
        let payment_one = format!("pay-read-{}", uuid::Uuid::new_v4());
        let payment_two = format!("pay-read-{}", uuid::Uuid::new_v4());

        sqlx::query("insert into organizations (id, name) values ($1, 'Read tenant one'), ($2, 'Read tenant two')")
            .bind(&org_one).bind(&org_two).execute(&db).await.unwrap();
        sqlx::query("insert into invoices (id, organization_id, reference, amount_minor, amount_paid_minor, status) values ($1, $2, 'INV-ONE', 500, 500, 'paid'), ($3, $4, 'INV-TWO', 900, 0, 'open')")
            .bind(&invoice_one).bind(&org_one).bind(&invoice_two).bind(&org_two)
            .execute(&db).await.unwrap();
        sqlx::query("insert into payments (id, organization_id, invoice_id, amount_minor, currency, reference, provider, provider_reference, status, reconciliation_status) values ($1, $2, $3, 500, 'KES', 'ORDER-ONE', 'mpesa', 'MP-ONE', 'succeeded', 'matched'), ($4, $5, $6, 900, 'KES', 'ORDER-TWO', 'airtel', 'AM-TWO', 'succeeded', 'unmatched')")
            .bind(&payment_one).bind(&org_one).bind(&invoice_one)
            .bind(&payment_two).bind(&org_two).bind(&invoice_two)
            .execute(&db).await.unwrap();
        sqlx::query("insert into payment_attempts (id, payment_id, organization_id, provider, status, provider_reference) values ($1, $2, $3, 'mpesa', 'succeeded', 'MP-ONE')")
            .bind(uuid::Uuid::new_v4()).bind(&payment_one).bind(&org_one)
            .execute(&db).await.unwrap();

        let token = "nc_test_financial_read_test";
        let mut store = Store::default();
        store.keys.insert(hash(token), org_one.clone());
        let app = App { store: Arc::new(Mutex::new(store)), db: Some(db.clone()) };
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {token}")).unwrap());

        let (invoice_status, Json(invoice_body)) = h_inv_list(State(app.clone()), headers.clone()).await.unwrap();
        assert_eq!(invoice_status, StatusCode::OK);
        let invoices = invoice_body.as_array().expect("invoice response should be an array");
        assert_eq!(invoices.len(), 1);
        assert_eq!(invoices[0]["reference"], "INV-ONE");

        let (payment_status, Json(payment_body)) = h_pay_list(State(app.clone()), headers.clone()).await.unwrap();
        assert_eq!(payment_status, StatusCode::OK);
        let payments = payment_body.as_array().expect("payment response should be an array");
        assert_eq!(payments.len(), 1);
        assert_eq!(payments[0]["id"], payment_one);
        assert_eq!(payments[0]["attempts"].as_array().unwrap().len(), 1);

        let (detail_status, Json(detail_body)) = h_pay_get(State(app.clone()), headers.clone(), Path(payment_one.clone())).await.unwrap();
        assert_eq!(detail_status, StatusCode::OK);
        assert_eq!(detail_body["reference"], "ORDER-ONE");

        let hidden = h_pay_get(State(app.clone()), headers.clone(), Path(payment_two.clone())).await;
        assert!(matches!(hidden, Err(ApiErr(StatusCode::NOT_FOUND, _))));

        let (_, Json(reconciliation)) = h_recon(State(app.clone()), headers.clone()).await.unwrap();
        assert_eq!(reconciliation["matched"], 1);
        assert_eq!(reconciliation["unmatched"], 0);

        sqlx::query("delete from organizations where id in ($1, $2)")
            .bind(&org_one).bind(&org_two).execute(&db).await.unwrap();
    }

    #[tokio::test]
    async fn postgres_reconciliation_run_updates_typed_financial_records() {
        let Ok(database_url) = std::env::var("DATABASE_URL") else {
            return;
        };
        let db = PgPoolOptions::new().max_connections(1).connect(&database_url).await.unwrap();
        sqlx::migrate!().run(&db).await.unwrap();

        let org = format!("recon-test-{}", uuid::Uuid::new_v4());
        let invoice_id = format!("inv-recon-{}", uuid::Uuid::new_v4());
        let payment_one = format!("pay-recon-{}", uuid::Uuid::new_v4());
        let payment_two = format!("pay-recon-{}", uuid::Uuid::new_v4());
        let reference = format!("LATE-INV-{}", uuid::Uuid::new_v4());

        sqlx::query("insert into organizations (id, name) values ($1, 'Reconciliation test tenant')")
            .bind(&org).execute(&db).await.unwrap();
        sqlx::query("insert into payments (id, organization_id, amount_minor, currency, reference, provider, status, reconciliation_status) values ($1, $2, 300, 'KES', $3, 'mpesa', 'succeeded', 'unmatched'), ($4, $5, 700, 'KES', $6, 'airtel', 'succeeded', 'unmatched')")
            .bind(&payment_one).bind(&org).bind(&reference)
            .bind(&payment_two).bind(&org).bind(&reference)
            .execute(&db).await.unwrap();
        sqlx::query("insert into invoices (id, organization_id, reference, amount_minor, amount_paid_minor, currency, status) values ($1, $2, $3, 1000, 0, 'KES', 'open')")
            .bind(&invoice_id).bind(&org).bind(&reference)
            .execute(&db).await.unwrap();

        let token = "nc_test_reconciliation_run";
        let signing_secret = "reconciliation-test-secret";
        let mut store = Store::default();
        store.keys.insert(hash(token), org.clone());
        store.orgs.insert(org.clone(), Org { name: "Reconciliation test tenant".into(), secret: signing_secret.into() });
        let app = App { store: Arc::new(Mutex::new(store)), db: Some(db.clone()) };
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {token}")).unwrap());

        let (status, Json(body)) = h_recon_run(State(app.clone()), headers.clone()).await.unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["reconciled"], 2);

        let invoice: (i64, String) = sqlx::query_as("select amount_paid_minor, status from invoices where id = $1 and organization_id = $2")
            .bind(&invoice_id).bind(&org).fetch_one(&db).await.unwrap();
        assert_eq!(invoice, (1000, "paid".to_string()));

        let states: Vec<String> = sqlx::query_scalar("select reconciliation_status from payments where organization_id = $1 order by id")
            .bind(&org).fetch_all(&db).await.unwrap();
        assert_eq!(states.iter().filter(|state| *state == "partial").count(), 1);
        assert_eq!(states.iter().filter(|state| *state == "matched").count(), 1);

        let events: i64 = sqlx::query_scalar("select count(*) from webhook_events where organization_id = $1 and event_type = 'payment.reconciled'")
            .bind(&org).fetch_one(&db).await.unwrap();
        assert_eq!(events, 2);
        let audits: i64 = sqlx::query_scalar("select count(*) from audit_logs where organization_id = $1 and action = 'payment.reconciled'")
            .bind(&org).fetch_one(&db).await.unwrap();
        assert_eq!(audits, 2);

        let (_, Json(summary)) = h_recon(State(app.clone()), headers.clone()).await.unwrap();
        assert_eq!(summary["matched"], 1);
        assert_eq!(summary["partial"], 1);
        let (second_status, Json(second_body)) = h_recon_run(State(app.clone()), headers.clone()).await.unwrap();
        assert_eq!(second_status, StatusCode::OK);
        assert_eq!(second_body["reconciled"], 0);

        sqlx::query("delete from organizations where id = $1")
            .bind(&org).execute(&db).await.unwrap();
    }

    #[tokio::test]
    async fn postgres_manual_reconciliation_is_tenant_scoped_and_currency_safe() {
        let Ok(database_url) = std::env::var("DATABASE_URL") else {
            return;
        };
        let db = PgPoolOptions::new().max_connections(1).connect(&database_url).await.unwrap();
        sqlx::migrate!().run(&db).await.unwrap();

        let org = format!("manual-recon-test-{}", uuid::Uuid::new_v4());
        let invoice_id = format!("inv-manual-{}", uuid::Uuid::new_v4());
        let mismatch_invoice_id = format!("inv-currency-{}", uuid::Uuid::new_v4());
        let payment_id = format!("pay-manual-{}", uuid::Uuid::new_v4());
        let mismatch_payment_id = format!("pay-currency-{}", uuid::Uuid::new_v4());
        let invoice_reference = format!("CORRECT-INV-{}", uuid::Uuid::new_v4());
        let mismatch_reference = format!("USD-INV-{}", uuid::Uuid::new_v4());

        sqlx::query("insert into organizations (id, name) values ($1, 'Manual reconciliation tenant')")
            .bind(&org).execute(&db).await.unwrap();
        sqlx::query("insert into invoices (id, organization_id, reference, amount_minor, amount_paid_minor, currency, status) values ($1, $2, $3, 1000, 0, 'KES', 'open'), ($4, $5, $6, 800, 0, 'USD', 'open')")
            .bind(&invoice_id).bind(&org).bind(&invoice_reference)
            .bind(&mismatch_invoice_id).bind(&org).bind(&mismatch_reference)
            .execute(&db).await.unwrap();
        sqlx::query("insert into payments (id, organization_id, amount_minor, currency, reference, provider, status, reconciliation_status) values ($1, $2, 600, 'KES', 'WRONG-ORDER-REF', 'mpesa', 'succeeded', 'unmatched'), ($3, $4, 800, 'KES', 'USD-ORDER-REF', 'mpesa', 'succeeded', 'unmatched')")
            .bind(&payment_id).bind(&org).bind(&mismatch_payment_id).bind(&org)
            .execute(&db).await.unwrap();

        let token = "nc_test_manual_reconciliation";
        let mut store = Store::default();
        store.keys.insert(hash(token), org.clone());
        store.orgs.insert(org.clone(), Org { name: "Manual reconciliation tenant".into(), secret: "manual-reconciliation-secret".into() });
        let app = App { store: Arc::new(Mutex::new(store)), db: Some(db.clone()) };
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {token}")).unwrap());

        let (status, Json(body)) = h_recon_match(
            State(app.clone()), headers.clone(), Path(payment_id.clone()),
            Json(ManualMatchRequest { invoice_reference: invoice_reference.clone() }),
        ).await.unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["reconciliation"], "partial");
        assert_eq!(body["invoice_paid_minor"], 600);

        let invoice_paid: i64 = sqlx::query_scalar("select amount_paid_minor from invoices where id = $1")
            .bind(&invoice_id).fetch_one(&db).await.unwrap();
        assert_eq!(invoice_paid, 600);
        let payment_state: (String, String) = sqlx::query_as("select reconciliation_status, invoice_id from payments where id = $1")
            .bind(&payment_id).fetch_one(&db).await.unwrap();
        assert_eq!(payment_state.0, "partial");
        assert_eq!(payment_state.1, invoice_id);

        let mismatch = h_recon_match(
            State(app.clone()), headers.clone(), Path(mismatch_payment_id.clone()),
            Json(ManualMatchRequest { invoice_reference: mismatch_reference.clone() }),
        ).await;
        assert!(matches!(mismatch, Err(ApiErr(StatusCode::CONFLICT, _))));
        let unchanged: (String, i64) = sqlx::query_as("select reconciliation_status, amount_paid_minor from payments p join invoices i on i.organization_id=p.organization_id and i.reference=$2 where p.id=$1")
            .bind(&mismatch_payment_id).bind(&mismatch_reference).fetch_one(&db).await.unwrap();
        assert_eq!(unchanged, ("unmatched".to_string(), 0));

        let repeated = h_recon_match(
            State(app.clone()), headers.clone(), Path(payment_id.clone()),
            Json(ManualMatchRequest { invoice_reference: invoice_reference.clone() }),
        ).await;
        assert!(matches!(repeated, Err(ApiErr(StatusCode::CONFLICT, _))));

        let event_count: i64 = sqlx::query_scalar("select count(*) from webhook_events where organization_id=$1 and event_type='payment.reconciled'")
            .bind(&org).fetch_one(&db).await.unwrap();
        assert_eq!(event_count, 1);
        let audit_count: i64 = sqlx::query_scalar("select count(*) from audit_logs where organization_id=$1 and action='payment.manually_reconciled'")
            .bind(&org).fetch_one(&db).await.unwrap();
        assert_eq!(audit_count, 1);

        sqlx::query("delete from organizations where id=$1")
            .bind(&org).execute(&db).await.unwrap();
    }

    #[test]
    fn encrypted_secrets_round_trip_and_reject_tampering() {
        let key = [42_u8; 32];
        let secret = "whsec_test-signing-secret";
        let encrypted = encrypt_secret_with_key(secret, &key).unwrap();
        assert_ne!(encrypted, secret.as_bytes());
        assert_eq!(decrypt_secret_with_key(&encrypted, &key).unwrap(), secret);

        let mut tampered = encrypted.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(decrypt_secret_with_key(&tampered, &key).is_err());
        assert!(decrypt_secret_with_key(&encrypted, &[7_u8; 32]).is_err());
        assert!(decrypt_secret_with_key(&encrypted[..20], &key).is_err());
    }

    fn settlement_import_sample(batch_reference: &str) -> SettlementImport {
        SettlementImport {
            provider: "mpesa".into(),
            batch_reference: batch_reference.into(),
            currency: "KES".into(),
            settlement_date: Some("2026-12-18".into()),
            items: vec![
                SettlementItemInput { provider_reference: "SET-MATCH".into(), gross_amount_minor: 1000, fee_amount_minor: 20, net_amount_minor: 980, currency: None },
                SettlementItemInput { provider_reference: "SET-MISSING".into(), gross_amount_minor: 400, fee_amount_minor: 0, net_amount_minor: 400, currency: None },
                SettlementItemInput { provider_reference: "SET-AMOUNT".into(), gross_amount_minor: 1300, fee_amount_minor: 30, net_amount_minor: 1270, currency: None },
                SettlementItemInput { provider_reference: "SET-CURRENCY".into(), gross_amount_minor: 700, fee_amount_minor: 20, net_amount_minor: 680, currency: None },
                SettlementItemInput { provider_reference: "SET-AMBIGUOUS".into(), gross_amount_minor: 300, fee_amount_minor: 10, net_amount_minor: 290, currency: None },
                SettlementItemInput { provider_reference: "SET-FAILED".into(), gross_amount_minor: 200, fee_amount_minor: 5, net_amount_minor: 195, currency: None },
            ],
        }
    }

    #[tokio::test]
    async fn postgres_settlement_import_matches_and_is_tenant_scoped() {
        let Ok(database_url) = std::env::var("DATABASE_URL") else {
            return;
        };
        let db = PgPoolOptions::new().max_connections(1).connect(&database_url).await.unwrap();
        sqlx::migrate!().run(&db).await.unwrap();

        let org = format!("settlement-test-{}", uuid::Uuid::new_v4());
        let other_org = format!("settlement-other-{}", uuid::Uuid::new_v4());
        sqlx::query("insert into organizations (id, name) values ($1, 'Settlement test tenant'), ($2, 'Other settlement tenant')")
            .bind(&org).bind(&other_org).execute(&db).await.unwrap();

        for (id, reference, amount, status) in [
            ("settle-pay-1", "SET-MATCH", 1000_i64, "succeeded"),
            ("settle-pay-2", "SET-AMOUNT", 1200_i64, "succeeded"),
            ("settle-pay-3", "SET-CURRENCY", 700_i64, "succeeded"),
            ("settle-pay-4", "SET-AMBIGUOUS", 300_i64, "succeeded"),
            ("settle-pay-5", "SET-AMBIGUOUS", 300_i64, "succeeded"),
            ("settle-pay-6", "SET-FAILED", 200_i64, "failed"),
        ] {
            sqlx::query("insert into payments (id, organization_id, amount_minor, currency, provider, provider_reference, status, reconciliation_status) values ($1, $2, $3, $6, 'mpesa', $4, $5, 'pending')")
                .bind(format!("{id}-{}", uuid::Uuid::new_v4())).bind(&org).bind(amount).bind(reference).bind(status)
                .bind(if reference == "SET-CURRENCY" { "USD" } else { "KES" })
                .execute(&db).await.unwrap();
        }

        let token = "nc_test_settlement_import";
        let other_token = "nc_test_settlement_other";
        let mut store = Store::default();
        store.keys.insert(hash(token), org.clone());
        store.keys.insert(hash(other_token), other_org.clone());
        store.orgs.insert(org.clone(), Org { name: "Settlement test tenant".into(), secret: "settlement-test-signing-secret".into() });
        let app = App { store: Arc::new(Mutex::new(store)), db: Some(db.clone()) };
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {token}")).unwrap());

        let invalid_currency = h_settlement_import(
            State(app.clone()), headers.clone(),
            Json(SettlementImport {
                provider: "mpesa".into(), batch_reference: "INVALID-MIXED-CURRENCY".into(),
                currency: "KES".into(), settlement_date: None,
                items: vec![SettlementItemInput { provider_reference: "MIXED".into(), gross_amount_minor: 100, fee_amount_minor: 0, net_amount_minor: 100, currency: Some("USD".into()) }],
            }),
        ).await;
        assert!(matches!(invalid_currency, Err(ApiErr(StatusCode::BAD_REQUEST, _))));

        let (status, Json(body)) = h_settlement_import(
            State(app.clone()), headers.clone(), Json(settlement_import_sample("BATCH-2026-12-18")),
        ).await.unwrap();
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body["status"], "needs_review");
        assert_eq!(body["item_count"], 6);
        assert_eq!(body["gross_amount_minor"], 3900);
        assert_eq!(body["fee_amount_minor"], 85);
        assert_eq!(body["net_amount_minor"], 3815);
        assert_eq!(body["matched"], 1);
        assert_eq!(body["missing_payment"], 1);
        assert_eq!(body["amount_mismatch"], 1);
        assert_eq!(body["currency_mismatch"], 1);
        assert_eq!(body["ambiguous_payment"], 1);
        assert_eq!(body["exception"], 1);

        let batch_id = body["id"].as_str().unwrap().to_string();
        let item_rows: Vec<(String, i64)> = sqlx::query_as(
            "select match_status, count(*) from settlement_items where organization_id=$1 and batch_id=$2 group by match_status"
        ).bind(&org).bind(uuid::Uuid::parse_str(&batch_id).unwrap()).fetch_all(&db).await.unwrap();
        assert_eq!(item_rows.iter().map(|(_, count)| *count).sum::<i64>(), 6);

        let (detail_status, Json(detail)) = h_settlement_get(
            State(app.clone()), headers.clone(), Path(batch_id.clone()),
        ).await.unwrap();
        assert_eq!(detail_status, StatusCode::OK);
        assert_eq!(detail["items"].as_array().unwrap().len(), 6);

        let (list_status, Json(list)) = h_settlements(State(app.clone()), headers.clone()).await.unwrap();
        assert_eq!(list_status, StatusCode::OK);
        assert_eq!(list.as_array().unwrap().len(), 1);

        let duplicate = h_settlement_import(
            State(app.clone()), headers.clone(), Json(settlement_import_sample("BATCH-2026-12-18")),
        ).await;
        assert!(matches!(duplicate, Err(ApiErr(StatusCode::CONFLICT, _))));

        let late_payment_id = format!("settle-late-{}", uuid::Uuid::new_v4());
        sqlx::query("insert into payments (id, organization_id, amount_minor, currency, provider, provider_reference, status, reconciliation_status) values ($1, $2, 400, 'KES', 'mpesa', 'SET-MISSING', 'succeeded', 'pending')")
            .bind(&late_payment_id).bind(&org).execute(&db).await.unwrap();
        let (reprocess_status, Json(reprocess_body)) = h_settlement_reprocess(
            State(app.clone()), headers.clone(), Path(batch_id.clone()),
        ).await.unwrap();
        assert_eq!(reprocess_status, StatusCode::OK);
        assert_eq!(reprocess_body["newly_matched"], 1);
        assert_eq!(reprocess_body["matched_count"], 2);
        assert_eq!(reprocess_body["review_count"], 4);
        assert_eq!(reprocess_body["status"], "needs_review");

        let missing_after_reprocess: i64 = sqlx::query_scalar(
            "select count(*) from settlement_items where batch_id=$1 and organization_id=$2 and match_status='missing_payment'"
        ).bind(uuid::Uuid::parse_str(&batch_id).unwrap()).bind(&org).fetch_one(&db).await.unwrap();
        assert_eq!(missing_after_reprocess, 0);
        let linked_payment: Option<String> = sqlx::query_scalar(
            "select payment_id from settlement_items where batch_id=$1 and organization_id=$2 and provider_reference='SET-MISSING'"
        ).bind(uuid::Uuid::parse_str(&batch_id).unwrap()).bind(&org).fetch_one(&db).await.unwrap();
        assert_eq!(linked_payment.as_deref(), Some(late_payment_id.as_str()));

        let amount_mismatch_item: uuid::Uuid = sqlx::query_scalar(
            "select id from settlement_items where batch_id=$1 and organization_id=$2 and provider_reference='SET-AMOUNT'"
        ).bind(uuid::Uuid::parse_str(&batch_id).unwrap()).bind(&org).fetch_one(&db).await.unwrap();
        let amount_mismatch_payment: String = sqlx::query_scalar(
            "select id from payments where organization_id=$1 and provider_reference='SET-AMOUNT' limit 1"
        ).bind(&org).fetch_one(&db).await.unwrap();
        let mismatch_manual = h_settlement_manual_match(
            State(app.clone()),
            headers.clone(),
            Path((batch_id.clone(), amount_mismatch_item.to_string())),
            Json(ManualSettlementMatch {
                payment_id: amount_mismatch_payment,
                reason: "Provider gross amount differs".into(),
            }),
        ).await;
        assert!(matches!(mismatch_manual, Err(ApiErr(StatusCode::CONFLICT, _))));

        let ambiguous_item_id: uuid::Uuid = sqlx::query_scalar(
            "select id from settlement_items where batch_id=$1 and organization_id=$2 and provider_reference='SET-AMBIGUOUS'"
        ).bind(uuid::Uuid::parse_str(&batch_id).unwrap()).bind(&org).fetch_one(&db).await.unwrap();
        let ambiguous_payment_id: String = sqlx::query_scalar(
            "select id from payments where organization_id=$1 and provider_reference='SET-AMBIGUOUS' order by id limit 1"
        ).bind(&org).fetch_one(&db).await.unwrap();
        let (manual_status, Json(manual_body)) = h_settlement_manual_match(
            State(app.clone()),
            headers.clone(),
            Path((batch_id.clone(), ambiguous_item_id.to_string())),
            Json(ManualSettlementMatch {
                payment_id: ambiguous_payment_id.clone(),
                reason: "Verified against provider receipt".into(),
            }),
        ).await.unwrap();
        assert_eq!(manual_status, StatusCode::OK);
        assert_eq!(manual_body["matched_count"], 3);
        assert_eq!(manual_body["review_count"], 3);

        let second_manual = h_settlement_manual_match(
            State(app.clone()),
            headers.clone(),
            Path((batch_id.clone(), ambiguous_item_id.to_string())),
            Json(ManualSettlementMatch {
                payment_id: ambiguous_payment_id,
                reason: "Attempt duplicate match".into(),
            }),
        ).await;
        assert!(matches!(second_manual, Err(ApiErr(StatusCode::CONFLICT, _))));

        let selected_payment_link: String = sqlx::query_scalar(
            "select payment_id from settlement_items where batch_id=$1 and organization_id=$2 and provider_reference='SET-AMBIGUOUS'"
        ).bind(uuid::Uuid::parse_str(&batch_id).unwrap()).bind(&org).fetch_one(&db).await.unwrap();
        let duplicate_link = sqlx::query(
            "update settlement_items set payment_id=$3, match_status='matched' where id=(select id from settlement_items where batch_id=$1 and organization_id=$2 and provider_reference='SET-FAILED')"
        ).bind(uuid::Uuid::parse_str(&batch_id).unwrap()).bind(&org).bind(selected_payment_link)
            .execute(&db).await;
        assert!(duplicate_link.is_err(), "database must prevent one payment being allocated to two matched lines");

        let (_, Json(updated_list)) = h_settlements(State(app.clone()), headers.clone()).await.unwrap();
        assert_eq!(updated_list[0]["matched_count"], 3);
        assert_eq!(updated_list[0]["review_count"], 3);

        let mut cross_tenant_headers = HeaderMap::new();
        cross_tenant_headers.insert(header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {other_token}")).unwrap());
        let hidden = h_settlement_get(
            State(app.clone()), cross_tenant_headers, Path(batch_id),
        ).await;
        assert!(matches!(hidden, Err(ApiErr(StatusCode::NOT_FOUND, _))));

        let events: i64 = sqlx::query_scalar("select count(*) from webhook_events where organization_id=$1 and event_type='settlement.batch.imported'")
            .bind(&org).fetch_one(&db).await.unwrap();
        assert_eq!(events, 1);
        let reprocess_events: i64 = sqlx::query_scalar("select count(*) from webhook_events where organization_id=$1 and event_type='settlement.batch.reprocessed'")
            .bind(&org).fetch_one(&db).await.unwrap();
        assert_eq!(reprocess_events, 1);
        let manual_events: i64 = sqlx::query_scalar("select count(*) from webhook_events where organization_id=$1 and event_type='settlement.item.manually_matched'")
            .bind(&org).fetch_one(&db).await.unwrap();
        assert_eq!(manual_events, 1);
        let audits: i64 = sqlx::query_scalar("select count(*) from audit_logs where organization_id=$1 and action='settlement.batch.imported'")
            .bind(&org).fetch_one(&db).await.unwrap();
        assert_eq!(audits, 1);
        let reprocess_audits: i64 = sqlx::query_scalar("select count(*) from audit_logs where organization_id=$1 and action='settlement.batch.reprocessed'")
            .bind(&org).fetch_one(&db).await.unwrap();
        assert_eq!(reprocess_audits, 1);
        let manual_audits: i64 = sqlx::query_scalar("select count(*) from audit_logs where organization_id=$1 and action='settlement.item.manually_matched'")
            .bind(&org).fetch_one(&db).await.unwrap();
        assert_eq!(manual_audits, 1);

        sqlx::query("delete from organizations where id in ($1, $2)")
            .bind(&org).bind(&other_org).execute(&db).await.unwrap();
    }

    #[test]
    fn settlement_import_validation_rejects_invalid_currency_and_date() {
        assert!(valid_settlement_currency("KES"));
        assert!(valid_settlement_currency("USD"));
        assert!(!valid_settlement_currency("kes"));
        assert!(!valid_settlement_currency("KESH"));
        assert!(valid_settlement_date("2026-12-19"));
        assert!(valid_settlement_date("2024-02-29"));
        assert!(!valid_settlement_date("2025-02-29"));
        assert!(!valid_settlement_date("2026-02-30"));
        assert!(!valid_settlement_date("2026-13-19"));
        assert!(!valid_settlement_date("19-12-2026"));
        assert!(!valid_settlement_date("2026-1-19"));
    }

    #[test]
    fn webhook_url_requires_public_https_destination() {
        assert!(valid_webhook_url("http://example.com/hook").is_err());
        assert!(valid_webhook_url("https://localhost/hook").is_err());
        assert!(valid_webhook_url("https://127.0.0.1/hook").is_err());
        assert!(valid_webhook_url("https://10.0.0.8/hook").is_err());
        assert!(valid_webhook_url("https://user:pass@example.com/hook").is_err());
        assert!(valid_webhook_url("https://example.com/hook#fragment").is_err());
        assert!(valid_webhook_url("https://hooks.example.com/payments").is_ok());
    }
    #[test]
    fn webhook_url_rejects_local_metadata_hosts() {
        assert!(valid_webhook_url("https://metadata.google.internal/computeMetadata").is_err());
        assert!(valid_webhook_url("https://service.local/hook").is_err());
    }

    #[test]
    fn routes_to_first_provider_by_default() {
        let (mut s, o) = setup();
        let p = pay(&mut s, &o, req(100, None, "+254700000001"), None).unwrap();
        assert_eq!(p.provider.as_deref(), Some("mpesa"));
    }
    #[test]
    fn fails_over_when_provider_declines() {
        let (mut s, o) = setup();
        let p = pay(&mut s, &o, req(100, None, "+254700000099"), None).unwrap();
        assert_eq!(p.provider.as_deref(), Some("airtel"));
        assert_eq!(p.attempts.len(), 2);
    }
    #[test]
    fn fails_over_when_provider_down() {
        let (mut s, o) = setup();
        s.health.insert(format!("{o}:mpesa"), false);
        let p = pay(&mut s, &o, req(100, None, "+254700000001"), None).unwrap();
        assert_eq!(p.provider.as_deref(), Some("airtel"));
    }
    #[test]
    fn no_failover_fails_fast() {
        let (mut s, o) = setup();
        let mut r = req(100, None, "+254700000099");
        r.routing.failover = false;
        let p = pay(&mut s, &o, r, None).unwrap();
        assert_eq!(p.status, "failed");
        assert_eq!(p.attempts.len(), 1);
    }
    #[test]
    fn reconciles_exact_partial_and_overpaid() {
        let (mut s, o) = setup();
        invoice(&mut s, &o, "INV-1", 1000);
        invoice(&mut s, &o, "INV-2", 500);
        let a = pay(&mut s, &o, req(1000, Some("INV-1"), "+254700000001"), None).unwrap();
        let b = pay(&mut s, &o, req(200, Some("INV-2"), "+254700000001"), None).unwrap();
        let c = pay(&mut s, &o, req(400, Some("INV-2"), "+254700000001"), None).unwrap();
        assert_eq!(a.reconciliation, Recon::Matched);
        assert_eq!(b.reconciliation, Recon::Partial);
        assert_eq!(c.reconciliation, Recon::Overpaid);
        assert_eq!(s.invoices[0].status, InvStatus::Paid);
        assert_eq!(s.invoices[1].status, InvStatus::Overpaid);
    }
    #[test]
    fn rerun_picks_up_late_invoice() {
        let (mut s, o) = setup();
        let p = pay(&mut s, &o, req(300, Some("INV-9"), "+254700000001"), None).unwrap();
        assert_eq!(p.reconciliation, Recon::Unmatched);
        invoice(&mut s, &o, "INV-9", 300);
        assert_eq!(rerun(&mut s, &o), 1);
        assert_eq!(s.payments[0].reconciliation, Recon::Matched);
    }
    #[test]
    fn idempotency_key_prevents_duplicates() {
        let (mut s, o) = setup();
        let a = pay(&mut s, &o, req(100, None, "+254700000001"), Some("k1".into())).unwrap();
        let b = pay(&mut s, &o, req(100, None, "+254700000001"), Some("k1".into())).unwrap();
        assert_eq!(a.id, b.id);
        assert_eq!(s.payments.len(), 1);
    }
    #[test]
    fn idempotency_rejects_reused_key_with_different_payload() {
        let (mut s, o) = setup();
        pay(&mut s, &o, req(100, None, "+254700000001"), Some("same-key".into())).unwrap();
        let result = pay(&mut s, &o, req(200, None, "+254700000001"), Some("same-key".into()));
        assert!(matches!(result, Err(ApiErr(StatusCode::CONFLICT, _))));
        assert_eq!(s.payments.len(), 1);
    }
    #[test]
    fn tenants_are_isolated_and_events_verify() {
        let (mut s, o1) = setup();
        let (o2, _, _) = create_org(&mut s, "Other");
        invoice(&mut s, &o1, "INV-1", 100);
        let p = pay(&mut s, &o2, req(100, Some("INV-1"), "+254700000001"), None).unwrap();
        assert_eq!(p.reconciliation, Recon::Unmatched);
        let e = s.events.iter().find(|e| e.org == o2).unwrap();
        assert_eq!(e.signature, sign(&s.orgs[&o2].secret, &e.body));
    }
    #[test]
    fn rejects_bad_input() {
        let (mut s, o) = setup();
        assert!(pay(&mut s, &o, req(0, None, "+254700000001"), None).is_err());
        let mut r = req(10, None, "+254700000001");
        r.currency = "USD".into();
        assert!(pay(&mut s, &o, r, None).is_err());
    }
}
