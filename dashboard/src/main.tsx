import React, { useEffect, useMemo, useState } from "react";
import { createRoot } from "react-dom/client";
import { Activity, ArrowDownLeft, ArrowUpRight, Bell, ChevronDown, CircleHelp, Command, CreditCard, FileText, FileSpreadsheet, Gauge, KeyRound, Layers3, LogOut, Plus, RefreshCw, Search, ScrollText, Settings2, ShieldAlert, ShieldCheck, WalletCards, Webhook } from "lucide-react";
import "./styles.css";

type Payment = { id: string; amount: number; currency: string; status: string; provider?: string; reference?: string; created_at?: number; reconciliation?: string };
type Invoice = { id: string; reference: string; amount: number; paid: number; status: string; customer: string };
type Provider = { id: string; up: boolean };
type WebhookEndpoint = { id: string; url: string; description: string; event_types: string[]; enabled: boolean; created_at: string };
type WebhookDelivery = { id: string; event_id: string; status: string; attempts: number; last_http_status: number | null; last_error: string | null; created_at: string; delivered_at: string | null };
type ApiKeyRecord = { id: string; label: string; key_prefix: string; scopes: string[]; created_at: string; last_used_at: string | null; revoked_at: string | null; is_current: boolean };
type AuditLog = { id: string; actor_type: string; actor_id: string | null; action: string; resource_type: string; resource_id: string | null; metadata: Record<string, unknown>; created_at: string };
type SettlementBatch = { id: string; provider: string; batch_reference: string; currency: string; settlement_date: string | null; item_count: number; gross_amount_minor: number; fee_amount_minor: number; net_amount_minor: number; status: string; created_at: string; matched_count: number; review_count: number };
type SettlementItem = { id: string; payment_id: string | null; provider_reference: string; gross_amount_minor: number; fee_amount_minor: number; net_amount_minor: number; currency: string; match_status: string; created_at: string };
type SettlementDetail = { batch: SettlementBatch; items: SettlementItem[] };
type UnknownOutcome = { idempotency_key: string; request_hash_prefix: string; payment_reference: string | null; amount_minor: number | null; currency: string | null; provider: string | null; provider_reference: string | null; provider_attempt_count: number; created_at: string };
type SandboxPaymentPayload = { amount: number; currency: string; reference?: string; phone?: string; routing: { prefer: string[]; failover: boolean } };
const API = import.meta.env.VITE_API_URL || (import.meta.env.VITE_API_HOST ? `https://${import.meta.env.VITE_API_HOST}` : "http://localhost:8080");
const money = (n: number) => new Intl.NumberFormat("en-KE", { style: "currency", currency: "KES", maximumFractionDigits: 0 }).format(n / 100);
const settlementMoney = (n: number, currency: string) => new Intl.NumberFormat("en-KE", { style: "currency", currency, maximumFractionDigits: 2 }).format(n / 100);
function parseSettlementCsv(content: string): Array<Record<string, string | number>> {
  const source = content.replace(/^\uFEFF/, "");
  const rows: string[][] = [];
  let row: string[] = [], field = "", quoted = false;
  for (let i = 0; i < source.length; i++) {
    const char = source[i];
    if (quoted) {
      if (char === '"' && source[i + 1] === '"') { field += '"'; i++; }
      else if (char === '"') quoted = false;
      else field += char;
    } else if (char === '"' && field.length === 0) quoted = true;
    else if (char === ",") { row.push(field.trim()); field = ""; }
    else if (char === "\n" || char === "\r") {
      if (char === "\r" && source[i + 1] === "\n") i++;
      row.push(field.trim()); field = "";
      if (row.some(value => value.length > 0)) rows.push(row);
      row = [];
    } else field += char;
  }
  if (quoted) throw new Error("CSV contains an unclosed quoted field.");
  row.push(field.trim());
  if (row.some(value => value.length > 0)) rows.push(row);
  if (rows.length < 2) throw new Error("CSV must contain a header and at least one settlement row.");
  if (rows.length > 1001) throw new Error("CSV can contain at most 1,000 settlement rows.");

  const headers = rows[0].map(value => value.trim().toLowerCase());
  if (new Set(headers).size !== headers.length) throw new Error("CSV contains duplicate column names.");
  const dataRows = rows.slice(1).filter(values => values.some(value => value.trim().length > 0));
  for (let index = 0; index < dataRows.length; index++) {
    if (dataRows[index].length !== headers.length) {
      throw new Error("CSV row " + (index + 2) + " has " + dataRows[index].length + " columns; expected " + headers.length + ".");
    }
  }
  const column = (name: string) => headers.indexOf(name);
  const required = ["provider_reference", "gross_amount_minor", "fee_amount_minor", "net_amount_minor"];
  for (const name of required) if (column(name) < 0) throw new Error("CSV is missing the required column: " + name);
  const read = (values: string[], name: string) => {
    const index = column(name);
    return index < 0 ? "" : (values[index] || "").trim();
  };
  return dataRows.map((values, index) => {
    const provider_reference = read(values, "provider_reference");
    if (!provider_reference) throw new Error("CSV row " + (index + 2) + " has no provider_reference.");
    const parseMinor = (name: string) => {
      const value = read(values, name);
      if (!/^\d+$/.test(value)) throw new Error("CSV row " + (index + 2) + " has an invalid " + name + ".");
      const amount = Number(value);
      if (!Number.isSafeInteger(amount)) throw new Error("CSV row " + (index + 2) + " has an unsafe " + name + ".");
      return amount;
    };
    const gross_amount_minor = parseMinor("gross_amount_minor");
    const fee_amount_minor = parseMinor("fee_amount_minor");
    const net_amount_minor = parseMinor("net_amount_minor");
    if (gross_amount_minor <= 0 || fee_amount_minor < 0 || net_amount_minor < 0 || gross_amount_minor - fee_amount_minor !== net_amount_minor) {
      throw new Error("CSV row " + (index + 2) + " must satisfy gross_amount_minor - fee_amount_minor = net_amount_minor.");
    }
    const item: Record<string, string | number> = { provider_reference, gross_amount_minor, fee_amount_minor, net_amount_minor };
    const currency = read(values, "currency");
    if (currency) item.currency = currency.toUpperCase();
    return item;
  });
}

function App() {
  const [key, setKey] = useState(localStorage.getItem("paynexa_key") || "");
  const [orgName, setOrgName] = useState("");
  const [signupToken, setSignupToken] = useState("");
  const [org, setOrg] = useState(localStorage.getItem("paynexa_org") || "");
  const [tab, setTab] = useState("Overview");
  const [payments, setPayments] = useState<Payment[]>([]);
  const [invoices, setInvoices] = useState<Invoice[]>([]);
  const [providers, setProviders] = useState<Provider[]>([]);
  const [webhooks, setWebhooks] = useState<WebhookEndpoint[]>([]);
  const [webhookDeliveries, setWebhookDeliveries] = useState<Record<string, WebhookDelivery[]>>({});
  const [apiKeys, setApiKeys] = useState<ApiKeyRecord[]>([]);
  const [auditLogs, setAuditLogs] = useState<AuditLog[]>([]);
  const [settlements, setSettlements] = useState<SettlementBatch[]>([]);
  const [selectedSettlement, setSelectedSettlement] = useState<SettlementDetail | null>(null);
  const [settlementProvider, setSettlementProvider] = useState("mpesa");
  const [settlementBatchReference, setSettlementBatchReference] = useState("");
  const [settlementCurrency, setSettlementCurrency] = useState("KES");
  const [settlementDate, setSettlementDate] = useState(new Date().toISOString().slice(0, 10));
  const [settlementItemsJson, setSettlementItemsJson] = useState('[{"provider_reference":"QWERTY123","gross_amount_minor":250000,"fee_amount_minor":2500,"net_amount_minor":247500}]');
  const [unknownOutcomes, setUnknownOutcomes] = useState<UnknownOutcome[]>([]);
  const [paymentAmount, setPaymentAmount] = useState("100.00");
  const [paymentReference, setPaymentReference] = useState("");
  const [paymentPhone, setPaymentPhone] = useState("");
  const [paymentProvider, setPaymentProvider] = useState("mpesa");
  const [pendingSandboxPayment, setPendingSandboxPayment] = useState<{ key: string; payload: SandboxPaymentPayload; outcomeUnknown?: boolean } | null>(null);
  const [apiKeyLabel, setApiKeyLabel] = useState("Integration key");
  const [apiKeyScopes, setApiKeyScopes] = useState("*");
  const [createdApiKey, setCreatedApiKey] = useState("");
  const [webhookUrl, setWebhookUrl] = useState("");
  const [webhookDescription, setWebhookDescription] = useState("");
  const [webhookEvents, setWebhookEvents] = useState("payment.succeeded,payment.failed");
  const [webhookSecret, setWebhookSecret] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [showKey, setShowKey] = useState(false);
  const headers = useMemo(() => ({ Authorization: `Bearer ${key}`, "Content-Type": "application/json" }), [key]);
  async function request(path: string, init: RequestInit = {}) {
    const response = await fetch(API + path, { ...init, headers: { ...headers, ...(init.headers || {}) } });
    const body = await response.json().catch(() => ({}));
    if (!response.ok) throw new Error(body.error || `Request failed (${response.status})`);
    return body;
  }
  async function refresh() {
    if (!key) return;
    setBusy(true); setError("");
    try {
      const [p, i, v] = await Promise.all([request("/v1/payments"), request("/v1/invoices"), request("/v1/providers")]);
      setPayments(p); setInvoices(i); setProviders(v);
    } catch (e) { setError(e instanceof Error ? e.message : "Unable to load account data"); }
    finally { setBusy(false); }
  }
  useEffect(() => { void refresh(); }, [key]);
  useEffect(() => { if (key && tab === "Webhooks") void loadWebhooks(); if (key && tab === "API keys") void loadApiKeys(); if (key && tab === "Audit logs") void loadAuditLogs(); if (key && tab === "Reconciliation") void loadUnknownOutcomes(); if (key && tab === "Settlements") void loadSettlements(); }, [key, tab]);
  async function loadWebhooks() { try { const endpoints: WebhookEndpoint[] = await request("/v1/webhooks"); setWebhooks(endpoints); const entries = await Promise.all(endpoints.map(async endpoint => [endpoint.id, await request("/v1/webhooks/" + endpoint.id + "/deliveries")] as const)); setWebhookDeliveries(Object.fromEntries(entries)); } catch (e) { setError(e instanceof Error ? e.message : "Could not load webhook endpoints"); } }
  async function loadApiKeys() { try { const rows: ApiKeyRecord[] = await request("/v1/api-keys"); setApiKeys(rows); } catch (e) { setError(e instanceof Error ? e.message : "Could not load API keys"); } }
  async function loadAuditLogs() { try { const rows: AuditLog[] = await request("/v1/audit-logs"); setAuditLogs(rows); } catch (e) { setError(e instanceof Error ? e.message : "Could not load audit history"); } }
  async function loadSettlements() { try { const rows: SettlementBatch[] = await request("/v1/settlements"); setSettlements(rows); } catch (e) { setError(e instanceof Error ? e.message : "Could not load settlements"); } }
  async function loadSettlementDetails(id: string) { try { const detail: SettlementDetail = await request("/v1/settlements/" + encodeURIComponent(id)); setSelectedSettlement(detail); } catch (e) { setError(e instanceof Error ? e.message : "Could not load settlement details"); } }
  async function loadSettlementCsv(file: File) {
    setError(""); setNotice("");
    if (file.size > 2 * 1024 * 1024) {
      setError("Settlement CSV is too large. The maximum file size is 2 MB.");
      return;
    }
    try {
      const items = parseSettlementCsv(await file.text());
      if (!items.length) throw new Error("CSV does not contain any settlement rows.");
      setSettlementItemsJson(JSON.stringify(items, null, 2));
      setNotice("Loaded " + items.length + " CSV settlement lines. Review them before importing.");
    } catch (e) { setError(e instanceof Error ? e.message : "Could not read settlement CSV"); }
  }
  async function reprocessSettlement(id: string) {
    setError(""); setNotice(""); setBusy(true);
    try {
      const result = await request("/v1/settlements/" + encodeURIComponent(id) + "/reprocess", { method: "POST" });
      setNotice("Settlement rechecked: " + result.newly_matched + " new matches; " + result.review_count + " lines still need review.");
      await loadSettlements();
      await loadSettlementDetails(id);
    } catch (e) { setError(e instanceof Error ? e.message : "Could not reprocess settlement batch"); }
    finally { setBusy(false); }
  }
  async function importSettlement(e: React.FormEvent) {
    e.preventDefault(); setError(""); setNotice("");
    let items: unknown;
    try { items = JSON.parse(settlementItemsJson); } catch { setError("Settlement lines must be valid JSON."); return; }
    if (!Array.isArray(items)) { setError("Settlement lines must be a JSON array."); return; }
    setBusy(true);
    try {
      const result = await request("/v1/settlements", { method: "POST", body: JSON.stringify({
        provider: settlementProvider,
        batch_reference: settlementBatchReference.trim(),
        currency: settlementCurrency.trim().toUpperCase(),
        settlement_date: settlementDate || undefined,
        items
      }) });
      setNotice("Settlement batch imported: " + result.matched + " matched and " + (result.item_count - result.matched) + " requiring review.");
      setSettlementBatchReference("");
      await loadSettlements();
      await loadSettlementDetails(result.id);
    } catch (e) { setError(e instanceof Error ? e.message : "Could not import settlement batch"); }
    finally { setBusy(false); }
  }
  async function loadUnknownOutcomes() { try { const rows: UnknownOutcome[] = await request("/v1/idempotency/unknown"); setUnknownOutcomes(rows); } catch (e) { setError(e instanceof Error ? e.message : "Could not load unknown payment outcomes"); } }
  async function createApiKey(e: React.FormEvent) { e.preventDefault(); setError(""); setCreatedApiKey(""); try { const data = await request("/v1/api-keys", { method: "POST", body: JSON.stringify({ label: apiKeyLabel, scopes: apiKeyScopes.split(",").map(value => value.trim()).filter(Boolean) }) }); setCreatedApiKey(data.api_key); setNotice("API key created. Copy it now; it will not be shown again."); setApiKeyLabel("Integration key"); setApiKeyScopes("*"); await loadApiKeys(); } catch (e) { setError(e instanceof Error ? e.message : "Could not create API key"); } }
  async function rotateApiKey(id: string) { if (!window.confirm("Rotate this API key? The old key will stop working immediately.")) return; const selected = apiKeys.find(item => item.id === id); setError(""); setCreatedApiKey(""); try { const data = await request("/v1/api-keys/" + id + "/rotate", { method: "POST" }); if (selected?.is_current) { setKey(data.api_key); localStorage.setItem("paynexa_key", data.api_key); } else { await loadApiKeys(); } setCreatedApiKey(data.api_key); setNotice("API key rotated. Update the integration using it immediately."); } catch (e) { setError(e instanceof Error ? e.message : "Could not rotate API key"); } }
  async function revokeApiKey(id: string) { const selected = apiKeys.find(item => item.id === id); if (selected?.is_current) { setError("Rotate the current key instead of revoking it, so this dashboard keeps access."); return; } if (!window.confirm("Revoke this API key? Integrations using it will stop authenticating.")) return; try { await request("/v1/api-keys/" + id, { method: "DELETE" }); setNotice("API key revoked."); await loadApiKeys(); } catch (e) { setError(e instanceof Error ? e.message : "Could not revoke API key"); } }
  async function createWebhook(e: React.FormEvent) { e.preventDefault(); setError(""); setWebhookSecret(""); try { const data = await request("/v1/webhooks", { method: "POST", body: JSON.stringify({ url: webhookUrl, description: webhookDescription, event_types: webhookEvents.split(",").map(v => v.trim()).filter(Boolean) }) }); setWebhookSecret(data.signing_secret); setWebhookUrl(""); setWebhookDescription(""); await loadWebhooks(); } catch (e) { setError(e instanceof Error ? e.message : "Could not register webhook"); } }
  async function createSandboxPayment(e: React.FormEvent) {
    e.preventDefault(); setError(""); setBusy(true);
    const amount = Math.round(Number(paymentAmount) * 100);
    if (!Number.isFinite(amount) || amount <= 0) { setError("Enter a valid payment amount."); setBusy(false); return; }
    const payload: SandboxPaymentPayload = {
      amount,
      currency: "KES",
      reference: paymentReference.trim() || undefined,
      phone: paymentPhone.trim() || undefined,
      routing: { prefer: [paymentProvider], failover: true },
    };
    if (pendingSandboxPayment?.outcomeUnknown) {
      setError("This payment outcome is marked unknown. Check the provider status and the Reconciliation queue; do not retry it automatically.");
      setBusy(false); return;
    }
    if (pendingSandboxPayment && JSON.stringify(pendingSandboxPayment.payload) !== JSON.stringify(payload)) {
      setError("A payment with an unconfirmed result is still pending. Retry the unchanged request with its original idempotency key; do not change the details or start another payment.");
      setBusy(false); return;
    }
    const idempotencyKey = pendingSandboxPayment?.key || crypto.randomUUID();
    if (!pendingSandboxPayment) setPendingSandboxPayment({ key: idempotencyKey, payload });
    try {
      await request("/v1/payments", {
        method: "POST",
        headers: { "Idempotency-Key": idempotencyKey },
        body: JSON.stringify(payload),
      });
      setPendingSandboxPayment(null);
      setNotice("Sandbox payment result confirmed. Its result is now in the payments list.");
      setPaymentReference(""); setPaymentPhone("");
      await refresh();
    } catch (e) {
      const message = e instanceof Error ? e.message : "Sandbox payment result was not confirmed";
      if (pendingSandboxPayment && message.toLowerCase().includes("payment outcome is unknown")) {
        setPendingSandboxPayment({ ...pendingSandboxPayment, outcomeUnknown: true });
        setError(message + " Check the provider transaction status and the Reconciliation queue. Automatic retries are disabled for this attempt.");
      } else {
        setError(message + " The same idempotency key is retained for a safe retry. Do not submit a separate payment until this one is resolved.");
      }
    }
    finally { setBusy(false); }
  }
  async function createAccount(e: React.FormEvent) {
    e.preventDefault(); setBusy(true); setError("");
    try {
      const data = await request("/v1/organizations", { method: "POST", headers: { "X-PayNexa-Signup-Token": signupToken }, body: JSON.stringify({ name: orgName }) });
      setKey(data.api_key); setOrg(data.org_id); localStorage.setItem("paynexa_key", data.api_key); localStorage.setItem("paynexa_org", data.org_id);
      setNotice("Account created. Copy and store your API key securely; it is only shown once.");
      setShowKey(true);
    } catch (e) { setError(e instanceof Error ? e.message : "Account setup failed"); }
    finally { setBusy(false); }
  }
  async function rotateWebhookSecret(id: string) { if (!window.confirm("Rotate this endpoint signing secret? Your receiver must be updated immediately.")) return; try { const data = await request(`/v1/webhooks/${id}/rotate-secret`, { method: "POST" }); setWebhookSecret(data.signing_secret); setNotice("Webhook signing secret rotated. Update your receiver with the new secret immediately."); } catch (e) { setError(e instanceof Error ? e.message : "Could not rotate signing secret"); } }
  async function updateWebhook(id: string, enabled: boolean) { try { await request(`/v1/webhooks/${id}`, { method: "PATCH", body: JSON.stringify({ enabled }) }); await loadWebhooks(); } catch (e) { setError(e instanceof Error ? e.message : "Could not update endpoint"); } }
  async function deleteWebhook(id: string) { if (!window.confirm("Delete this webhook endpoint and its pending deliveries?")) return; try { await request(`/v1/webhooks/${id}`, { method: "DELETE" }); await loadWebhooks(); } catch (e) { setError(e instanceof Error ? e.message : "Could not delete endpoint"); } }
  function signOut() { localStorage.removeItem("paynexa_key"); localStorage.removeItem("paynexa_org"); setKey(""); setOrg(""); setPayments([]); setInvoices([]); }
  const succeeded = payments.filter(p => p.status === "succeeded");
  const volume = succeeded.reduce((sum, p) => sum + p.amount, 0);
  const pending = payments.filter(p => ["pending", "unmatched", "partial", "overpaid", "exception"].includes(p.reconciliation || "")).length;
  const nav = [{ name: "Overview", icon: Gauge }, { name: "Payments", icon: CreditCard }, { name: "Invoices", icon: FileText }, { name: "Providers", icon: Layers3 }, { name: "Reconciliation", icon: Activity }, { name: "Settlements", icon: FileSpreadsheet }, { name: "API keys", icon: KeyRound }, { name: "Audit logs", icon: ScrollText }, { name: "Webhooks", icon: Webhook }];
  if (!key) return <main className="setup"><div className="setup-card"><div className="brand-mark">N</div><p className="eyebrow">NABIBIA SYSTEMS PRESENTS</p><h1>Move money.<br/><span>Without the complexity.</span></h1><p className="muted">Create your PayNexa sandbox workspace to explore payment orchestration and reconciliation.</p><form onSubmit={createAccount}><label>Business or organisation name</label><input required minLength={2} value={orgName} onChange={e=>setOrgName(e.target.value)} placeholder="e.g. Acme SACCO"/><label>Invite token <small>(required when the API uses PostgreSQL)</small></label><input type="password" autoComplete="off" value={signupToken} onChange={e=>setSignupToken(e.target.value)} placeholder="Enter the invite token provided by the administrator"/><button className="primary full" disabled={busy}>{busy ? "Creating workspace…" : "Create sandbox workspace"} <ArrowUpRight size={17}/></button></form>{error && <p className="error">{error}</p>}<p className="fine">Sandbox environment · No real money is moved</p></div></main>;
  return <div className="shell"><aside className="sidebar"><div className="brand"><div className="brand-mark">N</div><div><strong>paynexa</strong><small>PAYMENTS INFRASTRUCTURE</small></div></div><div className="workspace"><div className="avatar">P</div><div><strong>{org || "Your workspace"}</strong><small>Sandbox environment</small></div><ChevronDown size={15}/></div><p className="nav-label">WORKSPACE</p><nav>{nav.map(item=><button key={item.name} className={tab===item.name?"nav-item active":"nav-item"} onClick={()=>setTab(item.name)}><item.icon size={17}/>{item.name}</button>)}</nav><div className="sidebar-bottom"><div className="help"><CircleHelp size={17}/><span>Developer support<small>API guides & resources</small></span></div><button className="nav-item" onClick={signOut}><LogOut size={17}/>Sign out</button><div className="profile"><div className="avatar">DN</div><span><strong>Nabibia Systems</strong><small>Account owner</small></span><Settings2 size={16}/></div></div></aside><main className="main"><header className="topbar"><div className="crumb">Workspace <span>/</span> <strong>{tab}</strong></div><div className="top-actions"><span className="env"><i/>SANDBOX</span><button className="icon-btn" title="Notifications"><Bell size={18}/></button><div className="user-avatar">DN</div></div></header><section className="content"><div className="page-head"><div><p className="eyebrow">PAYNEXA / {tab.toUpperCase()}</p><h1>{tab==="Overview"?"Good evening.":tab}</h1><p className="muted">{tab==="Overview"?"Here's what's happening across your payment operations.":"Monitor and manage your payment operations."}</p></div><button className="secondary" onClick={()=>void refresh()} disabled={busy}><RefreshCw size={15} className={busy?"spin":""}/> Refresh</button></div>{error&&<div className="alert">{error}</div>}{notice&&<div className="notice">{notice}{showKey&&<div className="key-reveal"><code>{key}</code><button onClick={()=>navigator.clipboard.writeText(key)}>Copy key</button><button onClick={()=>setShowKey(false)}>Hide</button></div>}</div>}
{tab==="Overview"&&<><div className="stats"><Stat label="Total processed" value={money(volume)} change="Successful payments" icon={WalletCards}/><Stat label="Payments" value={String(payments.length)} change={`${succeeded.length} successful`} icon={ArrowDownLeft}/><Stat label="Invoices" value={String(invoices.length)} change={`${invoices.filter(i=>i.status==="paid").length} paid`} icon={FileText}/><Stat label="Needs review" value={String(pending)} change="Unmatched or pending" icon={ShieldCheck}/></div><div className="grid-two"><section className="panel"><div className="panel-head"><div><h2>Payment activity</h2><p>Recent transactions across providers</p></div><button className="text-btn" onClick={()=>setTab("Payments")}>View all <ArrowUpRight size={14}/></button></div><PaymentTable rows={payments.slice(0,6)}/></section><section className="panel"><div className="panel-head"><div><h2>Provider status</h2><p>Connection availability</p></div><span className="live"><i/>LIVE</span></div>{providers.map(p=><div className="provider-row" key={p.id}><div className="provider-logo">{p.id.slice(0,1).toUpperCase()}</div><div><strong>{p.id==="mpesa"?"M-Pesa":p.id==="airtel"?"Airtel Money":"Card payments"}</strong><small>{p.id} adapter</small></div><span className={p.up?"status good":"status bad"}>{p.up?"Available":"Unavailable"}</span></div>)}<div className="provider-foot">Provider adapters currently run in deterministic sandbox mode.</div></section></div><section className="panel"><div className="panel-head"><div><h2>Recent invoices</h2><p>Invoice collection and settlement status</p></div><button className="text-btn" onClick={()=>setTab("Invoices")}>View invoices <ArrowUpRight size={14}/></button></div><InvoiceTable rows={invoices.slice(0,5)}/></section></>}
{tab==="Payments"&&<><section className="panel"><div className="panel-head"><div><h2>Run a sandbox payment</h2><p>Test a provider adapter without moving real money. A unique idempotency key is generated for each submission.</p></div><span className="env">SANDBOX ONLY</span></div><form className="invoice-form" onSubmit={createSandboxPayment}><label>Amount (KES)<input type="number" min="1" step="0.01" required disabled={!!pendingSandboxPayment} value={paymentAmount} onChange={e=>setPaymentAmount(e.target.value)} placeholder="100.00"/></label><label>Provider preference<select disabled={!!pendingSandboxPayment} value={paymentProvider} onChange={e=>setPaymentProvider(e.target.value)}><option value="mpesa">M-Pesa simulation</option><option value="airtel">Airtel Money simulation</option><option value="card">Card simulation</option></select></label><label>Merchant reference<input disabled={!!pendingSandboxPayment} value={paymentReference} onChange={e=>setPaymentReference(e.target.value)} placeholder="e.g. ORDER-1001"/></label><label>Phone number (mobile money tests)<input disabled={!!pendingSandboxPayment} value={paymentPhone} onChange={e=>setPaymentPhone(e.target.value)} placeholder="2547XXXXXXXX"/></label><button className="primary" disabled={busy || !!pendingSandboxPayment?.outcomeUnknown}><ArrowUpRight size={15}/> {pendingSandboxPayment?.outcomeUnknown?"Provider review required":pendingSandboxPayment?"Retry same payment safely":"Submit sandbox payment"}</button>{pendingSandboxPayment&&<><p className="muted">Pending idempotency key: <code>{pendingSandboxPayment.key}</code>. The payment details are locked until the original result is confirmed.</p>{pendingSandboxPayment.outcomeUnknown&&<button type="button" className="secondary" onClick={()=>{if(window.confirm("Only continue if you have checked the provider and confirmed that no charge was made. Clear this local pending attempt and start a new sandbox payment?")){setPendingSandboxPayment(null);setError("");}}}>I verified no charge — clear this test</button>}</>}</form><p className="provider-foot">Provider adapters are deterministic simulations. M-Pesa declines test numbers ending in 99, Airtel Money declines numbers ending in 77, and card simulation declines amounts above KES 10,000. These rules are for testing only.</p></section><section className="panel"><div className="panel-head"><div><h2>All payments</h2><p>Payment attempts and normalized status</p></div><button className="secondary" onClick={()=>void refresh()}><RefreshCw size={15}/> Refresh</button></div><PaymentTable rows={payments}/></section></>}
{tab==="Invoices"&&<Invoices invoices={invoices} request={request} refresh={refresh}/>}
{tab==="Providers"&&<section className="panel"><div className="panel-head"><div><h2>Payment providers</h2><p>Sandbox adapters and availability</p></div></div>{providers.map(p=><div className="provider-row" key={p.id}><div className="provider-logo">{p.id[0].toUpperCase()}</div><div><strong>{p.id}</strong><small>Deterministic sandbox adapter</small></div><span className={p.up?"status good":"status bad"}>{p.up?"Available":"Unavailable"}</span></div>)}</section>}
{tab==="Reconciliation"&&<><section className="panel"><div className="panel-head"><div><h2>Reconciliation queue</h2><p>Payments matched against invoice references</p></div><button className="secondary" onClick={async()=>{await request("/v1/reconciliation/run",{method:"POST"});await refresh();}}><RefreshCw size={15}/> Run reconciliation</button></div><PaymentTable rows={payments.filter(p=>p.reconciliation!=="matched")}/>{payments.filter(p=>p.reconciliation==="unmatched"||p.reconciliation==="exception").map(payment=><ManualMatchRow key={payment.id} payment={payment} request={request} refresh={refresh}/> )}</section><section className="panel"><div className="panel-head"><div><h2>Unknown payment outcomes</h2><p>Provider execution may have happened, but the result was not durably saved.</p></div><button className="secondary" onClick={()=>void loadUnknownOutcomes()}><RefreshCw size={15}/> Refresh</button></div>{unknownOutcomes.length?unknownOutcomes.map(item=><div className="provider-row" key={item.idempotency_key}><div className="provider-logo"><ShieldAlert size={17}/></div><div><strong>{item.idempotency_key}</strong><small>{item.payment_reference || "No merchant reference"} · {item.amount_minor !== null ? money(item.amount_minor) : "Amount unavailable"} · Request fingerprint {item.request_hash_prefix}… · {new Date(item.created_at).toLocaleString()}</small><small>Last provider attempted: {item.provider || "Not recorded"} · Attempts: {item.provider_attempt_count}</small>{item.provider_reference&&<small>Provider transaction reference: {item.provider_reference}</small>}</div><span className="status bad">Unknown</span></div>):<p className="empty-cell">No unknown payment outcomes are recorded.</p>}<p className="provider-foot">Check the transaction status with the payment provider before taking action. Do not reuse an unknown idempotency key or initiate another charge until the provider confirms the original outcome.</p></section></>}
{tab==="Settlements"&&<><section className="panel"><div className="panel-head"><div><h2>Import provider settlement</h2><p>Import statement line items and compare them with recorded payments. Amounts are in minor units.</p></div><span className="env">POSTGRESQL</span></div><form className="invoice-form" onSubmit={importSettlement}><label>Provider<select value={settlementProvider} onChange={e=>setSettlementProvider(e.target.value)}><option value="mpesa">M-Pesa</option><option value="airtel">Airtel Money</option><option value="card">Card payments</option></select></label><label>Batch reference<input required maxLength={120} value={settlementBatchReference} onChange={e=>setSettlementBatchReference(e.target.value)} placeholder="e.g. MPESA-SETTLEMENT-001"/></label><label>Currency<input required maxLength={3} value={settlementCurrency} onChange={e=>setSettlementCurrency(e.target.value.toUpperCase())} placeholder="KES"/></label><label>Settlement date<input type="date" value={settlementDate} onChange={e=>setSettlementDate(e.target.value)}/></label><label className="wide">Load settlement CSV<input type="file" accept=".csv,text/csv" onChange={e=>{const file=e.target.files?.[0];if(file)void loadSettlementCsv(file);e.target.value="";}}/><small>CSV columns: provider_reference, gross_amount_minor, fee_amount_minor, net_amount_minor; optional currency. <a href="/settlement-template.csv" download>Download CSV template</a>.</small></label><label className="wide">Settlement items (JSON)<textarea required rows={7} value={settlementItemsJson} onChange={e=>setSettlementItemsJson(e.target.value)} spellCheck={false}/></label><p className="provider-foot">Each line requires provider_reference, gross_amount_minor, fee_amount_minor, and net_amount_minor. Gross minus fee must equal net. Re-imports and duplicate provider references are rejected.</p><button className="primary" disabled={busy}><Plus size={15}/>{busy?" Importing…":" Import settlement batch"}</button></form></section><section className="panel"><div className="panel-head"><div><h2>Settlement batches</h2><p>Recent provider statements and matched payment totals</p></div><button className="secondary" onClick={()=>void loadSettlements()}><RefreshCw size={15}/> Refresh</button></div>{settlements.length?settlements.map(batch=><div className="provider-row" key={batch.id}><div className="provider-logo"><FileSpreadsheet size={17}/></div><div><strong>{batch.provider.toUpperCase()} · {batch.batch_reference}</strong><small>{batch.settlement_date||"No settlement date"} · {batch.item_count} items · {batch.matched_count} matched · {batch.review_count} for review · Net {new Intl.NumberFormat("en-KE",{style:"currency",currency:batch.currency,maximumFractionDigits:2}).format(batch.net_amount_minor/100)}</small></div><span className={batch.status==="matched"?"status good":"status bad"}>{batch.status==="matched"?"Matched":"Needs review"}</span><button className="secondary" onClick={()=>void loadSettlementDetails(batch.id)}>View batch</button>{batch.status!=="matched"&&<button className="secondary" disabled={busy} onClick={()=>void reprocessSettlement(batch.id)}>Recheck matches</button>}</div>):<p className="empty-cell">No settlement batches imported yet.</p>}</section>{selectedSettlement&&<section className="panel"><div className="panel-head"><div><h2>{selectedSettlement.batch.provider.toUpperCase()} · {selectedSettlement.batch.batch_reference}</h2><p>{selectedSettlement.batch.item_count} items · Gross {settlementMoney(selectedSettlement.batch.gross_amount_minor, selectedSettlement.batch.currency)} · Fees {settlementMoney(selectedSettlement.batch.fee_amount_minor, selectedSettlement.batch.currency)} · Net {settlementMoney(selectedSettlement.batch.net_amount_minor, selectedSettlement.batch.currency)}</p></div><button className="secondary" onClick={()=>setSelectedSettlement(null)}>Close details</button></div><div className="table-wrap"><table><thead><tr><th>PROVIDER REFERENCE</th><th>GROSS</th><th>FEE</th><th>NET</th><th>PAYMENT</th><th>RESULT</th><th>MANUAL RESOLUTION</th></tr></thead><tbody>{selectedSettlement.items.map(item=><tr key={item.id}><td><strong>{item.provider_reference}</strong></td><td className="amount">{new Intl.NumberFormat("en-KE",{style:"currency",currency:item.currency,maximumFractionDigits:2}).format(item.gross_amount_minor/100)}</td><td className="amount">{new Intl.NumberFormat("en-KE",{style:"currency",currency:item.currency,maximumFractionDigits:2}).format(item.fee_amount_minor/100)}</td><td className="amount">{new Intl.NumberFormat("en-KE",{style:"currency",currency:item.currency,maximumFractionDigits:2}).format(item.net_amount_minor/100)}</td><td>{item.payment_id||"—"}</td><td><span className={`pill ${item.match_status==="matched"?"success":"failed"}`}>{item.match_status.replaceAll("_"," ")}</span></td><td>{item.match_status!=="matched"&&<ManualSettlementMatchForm batchId={selectedSettlement.batch.id} item={item} request={request} refresh={()=>loadSettlementDetails(selectedSettlement.batch.id)}/>}</td></tr>)}</tbody></table></div></section>}</>}
 {tab==="API keys"&&<><section className="panel"><div className="panel-head"><div><h2>API credentials</h2><p>Create separate keys for each integration and revoke them independently.</p></div></div><form className="invoice-form" onSubmit={createApiKey}><label>Key label<input required maxLength={80} value={apiKeyLabel} onChange={e=>setApiKeyLabel(e.target.value)} placeholder="e.g. Website integration"/></label><label>Permissions (comma-separated)<input value={apiKeyScopes} onChange={e=>setApiKeyScopes(e.target.value)} placeholder="payments:read,payments:write"/></label><p className="muted">Use * for full access, or choose from: payments:read, payments:write, invoices:read, invoices:write, providers:read, providers:write, reconciliation:read, reconciliation:write, events:read, webhooks:read, webhooks:write, api_keys:read, api_keys:write, audit_logs:read, settlements:read, settlements:write.</p><button className="primary"><Plus size={15}/> Create API key</button></form>{createdApiKey&&<div className="notice"><strong>Copy this API key now. It will not be shown again.</strong><div className="key-reveal"><code>{createdApiKey}</code><button onClick={()=>navigator.clipboard.writeText(createdApiKey)}>Copy key</button><button onClick={()=>setCreatedApiKey("")}>Hide</button></div></div>}</section><section className="panel"><div className="panel-head"><div><h2>Manage keys</h2><p>{apiKeys.filter(item=>!item.revoked_at).length} active key{apiKeys.filter(item=>!item.revoked_at).length===1?"":"s"}</p></div><button className="secondary" onClick={()=>void loadApiKeys()}><RefreshCw size={15}/> Refresh</button></div>{apiKeys.length?apiKeys.map(item=><div className="provider-row" key={item.id}><div className="provider-logo"><KeyRound size={17}/></div><div><strong>{item.label}</strong><small>{item.key_prefix}… · {item.scopes.includes("*")?"All permissions":item.scopes.join(", ")} · Created {new Date(item.created_at).toLocaleString()}{item.last_used_at?" · Last used "+new Date(item.last_used_at).toLocaleString():""}</small></div><span className={item.revoked_at?"status bad":item.is_current?"status good":"status"}>{item.revoked_at?"Revoked":item.is_current?"Current":"Active"}</span>{!item.revoked_at&&<><button className="secondary" onClick={()=>void rotateApiKey(item.id)}>Rotate</button><button className="secondary" disabled={item.is_current} onClick={()=>void revokeApiKey(item.id)}>Revoke</button></>}</div>):<p className="empty-cell">No API keys found.</p>}<p className="provider-foot">Only a key prefix and metadata are stored for display. Full API keys are hashed in the database and shown only when created or rotated. Rotate the current key to replace it without losing dashboard access.</p></section></>}
{tab==="Audit logs"&&<section className="panel"><div className="panel-head"><div><h2>Security and configuration activity</h2><p>Tenant-scoped history of credential and webhook changes</p></div><button className="secondary" onClick={()=>void loadAuditLogs()}><RefreshCw size={15}/> Refresh</button></div>{auditLogs.length?auditLogs.map(entry=><div className="provider-row" key={entry.id}><div className="provider-logo"><ScrollText size={17}/></div><div><strong>{entry.action}</strong><small>{entry.resource_type} · {entry.resource_id||"—"} · {entry.actor_type} · {new Date(entry.created_at).toLocaleString()}</small>{Object.keys(entry.metadata||{}).length>0&&<small>{Object.entries(entry.metadata).map(([field,value])=>`${field}: ${typeof value==="string"?value:JSON.stringify(value)}`).join(" · ")}</small>}</div><span className="status">Recorded</span></div>):<p className="empty-cell">No audit events have been recorded yet.</p>}<p className="provider-foot">The API returns the latest 100 recorded control-plane actions for this organisation. Audit history is read-only.</p></section>}
 {tab==="Webhooks"&&<><section className="panel"><div className="panel-head"><div><h2>Webhook endpoints</h2><p>Register HTTPS destinations for payment event notifications. Delivery worker is not active yet.</p></div></div><form className="invoice-form" onSubmit={createWebhook}><label>HTTPS endpoint URL<input required type="url" value={webhookUrl} onChange={e=>setWebhookUrl(e.target.value)} placeholder="https://your-domain.com/webhooks/paynexa"/></label><label>Description<input value={webhookDescription} onChange={e=>setWebhookDescription(e.target.value)} placeholder="Production payment notifications"/></label><label>Event types<input value={webhookEvents} onChange={e=>setWebhookEvents(e.target.value)} placeholder="payment.succeeded,payment.failed"/></label><button className="primary"><Plus size={15}/> Register endpoint</button></form>{webhookSecret&&<div className="notice"><strong>Copy your signing secret now. It is shown only once.</strong><div className="key-reveal"><code>{webhookSecret}</code><button onClick={()=>navigator.clipboard.writeText(webhookSecret)}>Copy secret</button><button onClick={()=>setWebhookSecret("")}>Hide</button></div></div>}</section><section className="panel"><div className="panel-head"><div><h2>Configured destinations</h2><p>{webhooks.length} endpoint{webhooks.length===1?"":"s"} registered</p></div><button className="secondary" onClick={()=>void loadWebhooks()}><RefreshCw size={15}/> Refresh</button></div>{webhooks.length?webhooks.map(w=><div className="webhook-item" key={w.id}><div className="provider-row"><div className="provider-logo"><Webhook size={17}/></div><div><strong>{w.description||w.url}</strong><small>{w.url} · {w.event_types.length?w.event_types.join(", "):"All event types"}</small></div><span className={w.enabled?"status good":"status bad"}>{w.enabled?"Enabled":"Disabled"}</span><button className="secondary" onClick={()=>void updateWebhook(w.id,!w.enabled)}>{w.enabled?"Disable":"Enable"}</button><button className="secondary" onClick={()=>void rotateWebhookSecret(w.id)}>Rotate secret</button><button className="text-btn" onClick={()=>void deleteWebhook(w.id)}>Delete</button></div><div className="delivery-list"><strong>Recent deliveries</strong>{(webhookDeliveries[w.id]||[]).slice(0,5).map(d=><div className="delivery-item" key={d.id}><span className={`pill ${d.status==="delivered"?"success":d.status==="failed"?"failed":"pending"}`}>{d.status}</span><span>{d.event_id}</span><span>{d.attempts} attempt{d.attempts===1?"":"s"}</span><span>{d.last_http_status?`HTTP ${d.last_http_status}`:"—"}</span>{d.last_error&&<small>{d.last_error}</small>}</div>)}{!(webhookDeliveries[w.id]||[]).length&&<small>No deliveries recorded yet.</small>}</div></div>):<p className="empty-cell">No webhook endpoints registered yet.</p>}<p className="provider-foot">Endpoint secrets are encrypted at rest. The worker must be running for queued deliveries to be sent. Refresh to view updated delivery results.</p></section></>}
<footer>PayNexa · Developed by Nabibia Systems <span>Built for dependable payment operations</span></footer></section></main></div>;
}
function Stat({label,value,change,icon:Icon}:{label:string;value:string;change:string;icon:React.ElementType}){return <div className="stat"><div className="stat-top"><span>{label}</span><Icon size={18}/></div><strong>{value}</strong><small>{change}</small></div>}
function PaymentTable({rows}:{rows:Payment[]}){return <div className="table-wrap"><table><thead><tr><th>PAYMENT</th><th>REFERENCE</th><th>PROVIDER</th><th>AMOUNT</th><th>STATUS</th><th>RECONCILIATION</th></tr></thead><tbody>{rows.map(p=><tr key={p.id}><td><strong>{p.id}</strong><small>{p.created_at?new Date(p.created_at*1000).toLocaleString():"—"}</small></td><td>{p.reference||"—"}</td><td>{p.provider||"—"}</td><td className="amount">{money(p.amount)}</td><td><span className={`pill ${p.status==="succeeded"?"success":"failed"}`}>{p.status}</span></td><td><span className={`pill ${p.reconciliation==="matched"?"success":p.reconciliation==="exception"?"failed":""}`}>{p.reconciliation||"pending"}</span></td></tr>)}{!rows.length&&<tr><td colSpan={6} className="empty-cell">No payments yet. Your payment activity will appear here.</td></tr>}</tbody></table></div>}
function ManualSettlementMatchForm({batchId,item,request,refresh}:{batchId:string;item:SettlementItem;request:(path:string,init?:RequestInit)=>Promise<any>;refresh:()=>Promise<void>}){
 const [paymentId,setPaymentId]=useState(""),[reason,setReason]=useState("");
 const [busy,setBusy]=useState(false),[error,setError]=useState("");
 async function submit(e:React.FormEvent){
  e.preventDefault();setError("");
  if(!paymentId.trim()||reason.trim().length<6){setError("Enter a payment ID and a reason (at least 6 characters).");return;}
  setBusy(true);
  try{
   await request("/v1/settlements/"+encodeURIComponent(batchId)+"/items/"+encodeURIComponent(item.id)+"/match",{method:"POST",body:JSON.stringify({payment_id:paymentId.trim(),reason:reason.trim()})});
   setPaymentId("");setReason("");await refresh();
  }catch(e){setError(e instanceof Error?e.message:"Could not manually match settlement item");}
  finally{setBusy(false);}
 }
 return <form className="settlement-match-form" onSubmit={submit}>
  <input required maxLength={160} value={paymentId} onChange={e=>setPaymentId(e.target.value)} placeholder="Successful payment ID"/>
  <input required minLength={6} maxLength={500} value={reason} onChange={e=>setReason(e.target.value)} placeholder="Reason for manual match"/>
  <button className="secondary" disabled={busy}>{busy?"Saving…":"Match"}</button>
  {error&&<small className="error">{error}</small>}
 </form>;
}
function ManualMatchRow({payment,request,refresh}:{payment:Payment;request:(path:string,init?:RequestInit)=>Promise<any>;refresh:()=>Promise<void>}){
 const [invoiceReference,setInvoiceReference]=useState(payment.reference||"");
 const [busy,setBusy]=useState(false),[error,setError]=useState("");
 async function submit(e:React.FormEvent){
  e.preventDefault();setError("");
  if(!invoiceReference.trim()){setError("Enter the target invoice reference.");return;}
  setBusy(true);
  try{
   await request(`/v1/reconciliation/${encodeURIComponent(payment.id)}/match`,{method:"POST",body:JSON.stringify({invoice_reference:invoiceReference.trim()})});
   await refresh();
  }catch(e){setError(e instanceof Error?e.message:"Could not match payment to invoice");}
  finally{setBusy(false);}
 }
 return <form className="invoice-form" onSubmit={submit}>
  <label>Manual match · {payment.id}<input required maxLength={120} value={invoiceReference} onChange={e=>setInvoiceReference(e.target.value)} placeholder="Enter the correct invoice reference"/></label>
  <button className="primary" disabled={busy}>{busy?"Matching…":"Match to invoice"}</button>
  {error&&<span className="error">{error}</span>}
 </form>;
}
function InvoiceTable({rows}:{rows:Invoice[]}){return <div className="table-wrap"><table><thead><tr><th>INVOICE</th><th>CUSTOMER</th><th>AMOUNT</th><th>PAID</th><th>STATUS</th></tr></thead><tbody>{rows.map(i=><tr key={i.id}><td><strong>{i.reference}</strong></td><td>{i.customer||"—"}</td><td>{money(i.amount)}</td><td>{money(i.paid)}</td><td><span className="pill success">{i.status}</span></td></tr>)}{!rows.length&&<tr><td colSpan={5} className="empty-cell">No invoices created yet.</td></tr>}</tbody></table></div>}
function Invoices({invoices,request,refresh}:{invoices:Invoice[];request:(path:string,init?:RequestInit)=>Promise<any>;refresh:()=>Promise<void>}){const [open,setOpen]=useState(false),[reference,setReference]=useState(""),[amount,setAmount]=useState(""),[customer,setCustomer]=useState(""),[error,setError]=useState("");async function submit(e:React.FormEvent){e.preventDefault();setError("");try{await request("/v1/invoices",{method:"POST",body:JSON.stringify({reference,amount:Math.round(Number(amount)*100),customer})});setOpen(false);setReference("");setAmount("");setCustomer("");await refresh();}catch(e){setError(e instanceof Error?e.message:"Could not create invoice");}}return <section className="panel"><div className="panel-head"><div><h2>Invoices</h2><p>Create invoices and track payment reconciliation</p></div><button className="primary" onClick={()=>setOpen(!open)}><Plus size={15}/> New invoice</button></div>{open&&<form className="invoice-form" onSubmit={submit}><label>Invoice reference<input required value={reference} onChange={e=>setReference(e.target.value)} placeholder="INV-1001"/></label><label>Customer<input value={customer} onChange={e=>setCustomer(e.target.value)} placeholder="Customer name"/></label><label>Amount (KES)<input required type="number" min="1" step="0.01" value={amount} onChange={e=>setAmount(e.target.value)} placeholder="2500.00"/></label><button className="primary">Create invoice</button>{error&&<span className="error">{error}</span>}</form>}<InvoiceTable rows={invoices}/></section>}
createRoot(document.getElementById("root")!).render(<React.StrictMode><App/></React.StrictMode>);