//! Nabibia Connect core: multi-tenant payment orchestration + reconciliation.
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{postgres::PgPoolOptions, PgPool};
use std::{
    collections::HashMap,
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
enum Recon { Pending, Matched, Partial, Overpaid, Unmatched }
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
enum InvStatus { Open, PartiallyPaid, Paid, Overpaid }

#[derive(Clone, Serialize, Deserialize)]
struct Attempt { provider: String, ok: bool, message: String }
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
struct Org { name: String, secret: String }

#[derive(Default)]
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
    let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    m.update(body.as_bytes());
    hex::encode(m.finalize().into_bytes())
}
fn uid(p: &str) -> String { format!("{p}_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]) }

fn create_org(s: &mut Store, name: &str) -> (String, String, String) {
    let (id, key, secret) = (uid("org"), format!("nc_live_{}", uuid::Uuid::new_v4().simple()), format!("whsec_{}", uuid::Uuid::new_v4().simple()));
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
    // Bind an idempotency key to the exact request payload. Reusing a key
    // with different payment details must never silently replay another charge.
    let request_hash = hash(&serde_json::to_string(&r).map_err(|_| bad("invalid payment request"))?);
    let ik = idem.map(|k| format!("{org}:{k}"));
    if let Some((id, previous_hash)) = ik.as_ref().and_then(|k| s.idem.get(k)) {
        if previous_hash != &request_hash {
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
        "org" => s.orgs.get(id).map(|o| (id.to_string(), json!({ "name": o.name, "secret": o.secret }))),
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
    async fn flush(&self) -> Result<(), ApiErr> {
        let mut dirty = std::mem::take(&mut self.lock().dirty);
        dirty.sort();
        dirty.dedup();
        let Some(db) = &self.db else { return Ok(()) };
        let rows: Vec<(String, String, String, Value)> = {
            let s = self.lock();
            dirty.iter().filter_map(|(k, id)| row(&s, k, id).map(|(o, d)| (k.to_string(), id.clone(), o, d))).collect()
        };
        if rows.is_empty() { return Ok(()); }
        let res: Result<(), sqlx::Error> = async {
            let mut tx = db.begin().await?;
            for (k, id, o, d) in rows {
                sqlx::query("insert into records (kind, id, org, doc) values ($1, $2, $3, $4) on conflict (kind, id) do update set doc = excluded.doc")
                    .bind(&k).bind(&id).bind(&o).bind(&d).execute(&mut *tx).await?;

                // Post each successful capture to a balanced, immutable journal.
                // The unique source key makes retries safe if a request is replayed.
                if k == "payment" && d["status"].as_str() == Some("succeeded") {
                    let currency = d["currency"].as_str().unwrap_or("KES");
                    let amount = d["amount"].as_i64().ok_or_else(|| sqlx::Error::Protocol("payment amount missing".into()))?;
                    let clearing_id: uuid::Uuid = sqlx::query_scalar(
                        "insert into ledger_accounts (org, code, name, account_type, currency) values ($1, 'provider_clearing', 'Provider clearing', 'asset', $2) on conflict (org, code, currency) do update set name = excluded.name returning id"
                    ).bind(&o).bind(currency).fetch_one(&mut *tx).await?;
                    let payable_id: uuid::Uuid = sqlx::query_scalar(
                        "insert into ledger_accounts (org, code, name, account_type, currency) values ($1, 'merchant_payable', 'Merchant payable', 'liability', $2) on conflict (org, code, currency) do update set name = excluded.name returning id"
                    ).bind(&o).bind(currency).fetch_one(&mut *tx).await?;
                    let journal_id: Option<uuid::Uuid> = sqlx::query_scalar(
                        "insert into ledger_transactions (org, source_type, source_id, currency, amount_minor, description) values ($1, 'payment', $2, $3, $4, 'Successful sandbox payment capture') on conflict (org, source_type, source_id) do nothing returning id"
                    ).bind(&o).bind(&id).bind(currency).bind(amount).fetch_optional(&mut *tx).await?;
                    if let Some(journal_id) = journal_id {
                        sqlx::query("insert into ledger_entries (transaction_id, account_id, debit_minor, credit_minor) values ($1, $2, $3, 0), ($1, $4, 0, $3)")
                            .bind(journal_id).bind(clearing_id).bind(amount).bind(payable_id).execute(&mut *tx).await?;
                    }
                }
            }
            tx.commit().await
        }.await;
        if let Err(e) = res {
            eprintln!("persist failed: {e}");
            // Do not lose dirty markers: a later successful request can retry
            // the write. The current request receives an error, never a false success.
            self.lock().dirty.extend(dirty);
            return Err(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "database persistence failed; retry the request with the same idempotency key".into()));
        }
        Ok(())
    }
}

async fn load(db: &PgPool) -> Result<Store, sqlx::Error> {
    let rows: Vec<(String, String, String, Value)> = sqlx::query_as("select kind, id, org, doc from records order by seq").fetch_all(db).await?;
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
    Ok(s)
}

// ---------- HTTP ----------
fn auth(s: &Store, h: &HeaderMap) -> Result<String, ApiErr> {
    let t = h.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(ApiErr(StatusCode::UNAUTHORIZED, "missing bearer API key".into()))?;
    s.keys.get(&hash(t)).cloned().ok_or(ApiErr(StatusCode::UNAUTHORIZED, "invalid API key".into()))
}

#[derive(Deserialize)]
struct NewOrg { name: String }
async fn h_org(State(a): State<App>, h: HeaderMap, Json(b): Json<NewOrg>) -> Out {
    // Fail closed: public tenant provisioning is disabled unless an operator
    // explicitly configures a provisioning token in the deployment environment.
    let expected = std::env::var("PROVISIONING_TOKEN")
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "organization provisioning is disabled".into()))?;
    let provided = h.get("x-provisioning-token")
        .and_then(|v| v.to_str().ok())
        .ok_or(ApiErr(StatusCode::UNAUTHORIZED, "missing provisioning token".into()))?;
    if provided.as_bytes() != expected.as_bytes() {
        return Err(ApiErr(StatusCode::UNAUTHORIZED, "invalid provisioning token".into()));
    }
    if b.name.trim().is_empty() { return Err(bad("name is required")); }
    let (id, key, secret) = create_org(&mut a.lock(), &b.name);
    a.flush().await?;
    ok(StatusCode::CREATED, json!({ "org_id": id, "api_key": key, "webhook_secret": secret, "note": "store the API key now; it is not shown again" }))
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
    a.flush().await?;
    ok(StatusCode::OK, json!({ "id": id, "up": b.up }))
}

#[derive(Deserialize)]
struct NewInv { reference: String, amount: i64, #[serde(default)] customer: String }
async fn h_inv_new(State(a): State<App>, h: HeaderMap, Json(b): Json<NewInv>) -> Out {
    let inv = {
        let mut s = a.lock();
        let org = auth(&s, &h)?;
        if b.amount <= 0 || b.reference.is_empty() { return Err(bad("reference and a positive amount are required")); }
        if s.invoices.iter().any(|i| i.org == org && i.reference == b.reference) {
            return Err(ApiErr(StatusCode::CONFLICT, "reference already exists".into()));
        }
        let inv = Invoice { id: uid("inv"), org, reference: b.reference, customer: b.customer, amount: b.amount, paid: 0, status: InvStatus::Open };
        s.invoices.push(inv.clone());
        s.touch("invoice", inv.id.clone());
        inv
    };
    a.flush().await?;
    ok(StatusCode::CREATED, inv)
}
async fn h_inv_list(State(a): State<App>, h: HeaderMap) -> Out {
    let s = a.lock();
    let org = auth(&s, &h)?;
    ok(StatusCode::OK, s.invoices.iter().filter(|i| i.org == org).collect::<Vec<_>>())
}

async fn h_pay(State(a): State<App>, h: HeaderMap, Json(b): Json<PayReq>) -> Out {
    let p = {
        let mut s = a.lock();
        let org = auth(&s, &h)?;
        let idem = h.get("idempotency-key").and_then(|v| v.to_str().ok()).map(String::from);
        pay(&mut s, &org, b, idem)?
    };
    a.flush().await?;
    ok(StatusCode::CREATED, p)
}
async fn h_pay_list(State(a): State<App>, h: HeaderMap) -> Out {
    let s = a.lock();
    let org = auth(&s, &h)?;
    ok(StatusCode::OK, s.payments.iter().filter(|p| p.org == org).collect::<Vec<_>>())
}
async fn h_pay_get(State(a): State<App>, h: HeaderMap, Path(id): Path<String>) -> Out {
    let s = a.lock();
    let org = auth(&s, &h)?;
    let p = s.payments.iter().find(|p| p.org == org && p.id == id).ok_or(ApiErr(StatusCode::NOT_FOUND, "payment not found".into()))?;
    ok(StatusCode::OK, p)
}

async fn h_recon(State(a): State<App>, h: HeaderMap) -> Out {
    let s = a.lock();
    let org = auth(&s, &h)?;
    let mine: Vec<&Payment> = s.payments.iter().filter(|p| p.org == org).collect();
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
    let needs_review: Vec<&&Payment> = mine.iter().filter(|p| matches!(p.reconciliation, Recon::Partial | Recon::Overpaid | Recon::Unmatched)).collect();
    ok(StatusCode::OK, json!({
        "matched": count(Recon::Matched), "partial": count(Recon::Partial), "overpaid": count(Recon::Overpaid), "unmatched": count(Recon::Unmatched),
        "needs_review": needs_review, "provider_performance": perf,
    }))
}
async fn h_recon_run(State(a): State<App>, h: HeaderMap) -> Out {
    let n = {
        let mut s = a.lock();
        let org = auth(&s, &h)?;
        rerun(&mut s, &org)
    };
    a.flush().await?;
    ok(StatusCode::OK, json!({ "reconciled": n }))
}
async fn h_ledger(State(a): State<App>, h: HeaderMap) -> Out {
    let org = {
        let s = a.lock();
        auth(&s, &h)?
    };
    let db = a.db.as_ref().ok_or(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "ledger reporting requires PostgreSQL".into()))?;
    let journals: Value = sqlx::query_scalar(
        "select coalesce(jsonb_agg(journal order by created_at desc), '[]'::jsonb) from (select t.created_at, jsonb_build_object('id', t.id, 'source_type', t.source_type, 'source_id', t.source_id, 'currency', t.currency, 'amount_minor', t.amount_minor, 'description', t.description, 'created_at', t.created_at, 'entries', (select coalesce(jsonb_agg(jsonb_build_object('account_code', a.code, 'account_name', a.name, 'debit_minor', e.debit_minor, 'credit_minor', e.credit_minor) order by e.id), '[]'::jsonb) from ledger_entries e join ledger_accounts a on a.id = e.account_id where e.transaction_id = t.id)) as journal from ledger_transactions t where t.org = $1) journals"
    ).bind(&org).fetch_one(db).await
        .map_err(|_| ApiErr(StatusCode::SERVICE_UNAVAILABLE, "could not read ledger".into()))?;
    ok(StatusCode::OK, json!({ "currency": "KES", "journals": journals }))
}

async fn h_events(State(a): State<App>, h: HeaderMap) -> Out {
    let s = a.lock();
    let org = auth(&s, &h)?;
    ok(StatusCode::OK, s.events.iter().filter(|e| e.org == org).collect::<Vec<_>>())
}

fn router(app: App) -> Router {
    Router::new()
        .route("/health", get(|| async { Json(json!({ "status": "ok" })) }))
        .route("/v1/organizations", post(h_org))
        .route("/v1/providers", get(h_providers))
        .route("/v1/providers/:id/health", post(h_health))
        .route("/v1/invoices", post(h_inv_new).get(h_inv_list))
        .route("/v1/payments", post(h_pay).get(h_pay_list))
        .route("/v1/payments/:id", get(h_pay_get))
        .route("/v1/reconciliation", get(h_recon))
        .route("/v1/reconciliation/run", post(h_recon_run))
        .route("/v1/events", get(h_events))
        .route("/v1/ledger", get(h_ledger))
        .with_state(app)
}

#[tokio::main]
async fn main() {
    let db = match std::env::var("DATABASE_URL") {
        Ok(url) => {
            let pool = PgPoolOptions::new()
                .max_connections(5)
                // PayNexa shares Inventra's Supabase Postgres project but owns
                // an isolated schema. Never fall back to public or Inventra's erp schema.
                .after_connect(|conn, _meta| Box::pin(async move {
                    sqlx::query("SET search_path TO paynexa, extensions")
                        .execute(conn)
                        .await?;
                    Ok(())
                }))
                .connect(&url)
                .await
                .expect("connect to PayNexa schema in DATABASE_URL");
            sqlx::migrate!().run(&pool).await.expect("run migrations");
            Some(pool)
        }
        Err(_) => {
            if std::env::var_os("RENDER_SERVICE_ID").is_some() {
                panic!("DATABASE_URL is required on Render; refusing to start with volatile in-memory payment state");
            }
            eprintln!("DATABASE_URL not set: running in local development memory mode; data is lost on restart");
            None
        }
    };
    let store = match &db { Some(p) => load(p).await.expect("load state"), None => Store::default() };
    let port = std::env::var("PORT").unwrap_or_else(|_| "8080".into());
    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}")).await.unwrap();
    println!("Nabibia Connect listening on :{port}");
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
    fn idempotency_key_rejects_changed_payload() {
        let (mut s, o) = setup();
        let _ = pay(&mut s, &o, req(100, Some("INV-A"), "+254700000001"), Some("same-key".into())).unwrap();
        let result = pay(&mut s, &o, req(200, Some("INV-B"), "+254700000001"), Some("same-key".into()));
        assert!(matches!(result, Err(ApiErr(StatusCode::CONFLICT, _))));
        assert_eq!(s.payments.len(), 1);
    }

    #[test]
    fn idempotency_keys_are_scoped_to_tenant() {
        let (mut s, o1) = setup();
        let (o2, _, _) = create_org(&mut s, "Second tenant");
        let a = pay(&mut s, &o1, req(100, None, "+254700000001"), Some("shared-key".into())).unwrap();
        let b = pay(&mut s, &o2, req(100, None, "+254700000001"), Some("shared-key".into())).unwrap();
        assert_ne!(a.id, b.id);
        assert_eq!(s.payments.len(), 2);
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
