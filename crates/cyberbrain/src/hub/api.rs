//! The hub's HTTP surface. Four routes, and three of them are read-only.
//!
//! Deliberately not the store's API: no recall, no retention, nothing that reaches into a
//! store and changes it. What a client may do here is hand over rows, hand over notes for
//! the bereiche it was granted, and say hello.
//!
//! Notes were added on 2026-09-10 and the sentence above was rewritten rather than left to
//! age into a falsehood. What has not changed: nothing here writes into anybody's store.
//! The hub holds what it was given, for the bereiche a device was granted, and rings 0 and
//! 1 are refused at three separate places — the sender, `ingest_notes`, and a CHECK on the
//! table itself.

use super::{HubStore, LicenceState, Refusal, ingest};
use axum::extract::{ConnectInfo, Form, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, Redirect};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;
use std::sync::{Arc, Mutex};

pub struct HubState {
    pub hub: Mutex<HubStore>,
    /// Who is signed in. In memory, so a restart signs everybody out.
    pub sessions: super::admin::Sessions,
    /// The port it is listening on, so the page can suggest an address for invitations.
    pub port: u16,
    /// Where the record lives, so the page can say so and find a licence beside it.
    pub record: std::path::PathBuf,
    /// Whether this surface is encrypted. Not cosmetic: it decides whether a password may
    /// be typed into it from anywhere but the machine itself, and whether the session
    /// cookie is marked `Secure`.
    pub encrypted: bool,
    /// The last thing the page did, shown once on the next render **of the same session**.
    /// Keyed by the session cookie: one slot for the whole hub showed a device token "shown
    /// once" to whoever rendered a page next (audit 2026-11-10, finding 4).
    pub flash: Mutex<std::collections::HashMap<String, Result<String, String>>>,
    /// Enrolment codes tried per address, so guessing is slowed, locked and on record.
    pub enrol_attempts: Arc<super::attempts::EnrolAttempts>,
    /// Refused sign-ins per address, so they are on record without filling it.
    pub sign_in_refusals: super::attempts::SignInRefusals,
}

pub fn router(state: Arc<HubState>) -> Router {
    Router::new()
        .route("/", get(page))
        .route("/claim", post(claim))
        .route("/login", get(login_page).post(login))
        // POST from the forms on the conflicts and requests pages, GET from the link on the
        // main page. With GET alone the forms answered 405 and the session stayed open.
        // POST only (N9, 2026-11-19): a GET that ends the session is one any other website
        // can trigger with an image tag; the same-origin rule below covers POSTs.
        .route("/logout", post(logout))
        .route("/password", post(change_password))
        .route("/licence", post(install_licence))
        .route("/devices", post(add_device))
        .route("/grants", post(add_grant))
        .route("/grants/{id}/revoke", post(revoke_grant))
        .route("/principals", post(add_principal))
        .route("/principals/{id}/revoke", post(revoke_principal))
        .route("/principals/{id}/bereiche", post(assign_bereich))
        .route(
            "/principals/{id}/bereiche/{bereich}/remove",
            post(unassign_bereich),
        )
        .route(
            "/principals/{id}/bereiche/{bereich}/approve",
            post(countersign_assignment),
        )
        .route("/enrolment-codes", post(add_enrolment_code))
        .route("/enrolment-codes/{id}/revoke", post(revoke_enrolment_code))
        .route("/health", get(health))
        .route("/api/v1/ingest", post(post_ingest))
        .route("/api/v1/enrol", post(post_enrol))
        .route("/api/v1/notes", post(post_notes))
        .route("/api/v1/erase", post(post_erase))
        .route("/api/v1/fetch", post(post_fetch))
        .route("/conflicts", get(get_conflicts))
        .route("/conflicts/{id}", post(post_conflict))
        .route("/requests", get(get_requests).post(post_request))
        .route("/requests/{id}/approve", post(approve))
        .route("/grants/{id}/approve", post(countersign))
        .route("/purges/{id}/approve", post(countersign_purge))
        .route("/api/v1/fleet", get(get_fleet))
        .layer(axum::middleware::from_fn(browser_guard))
        .layer(axum::middleware::from_fn(page_headers))
        .with_state(state)
}

/// S20: the hub's pages carry no script and load nothing from elsewhere, and say so, and no
/// answer (a device token shown once, a disclosure listing) stays in a browser cache.
const HUB_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; \
     frame-ancestors 'none'; base-uri 'none'";

async fn page_headers(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.entry(header::CONTENT_SECURITY_POLICY)
        .or_insert(axum::http::HeaderValue::from_static(HUB_CSP));
    h.entry(header::CACHE_CONTROL)
        .or_insert(axum::http::HeaderValue::from_static("no-store"));
    h.entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert(axum::http::HeaderValue::from_static("nosniff"));
    // `same-origin`, not `no-referrer`: under `no-referrer` a browser sends `Origin: null`
    // with a form, even to the page's own host, and `browser_guard` rightly refuses that.
    // Every form here answered 403 from 0.12.0 to 0.13.3, the sign-in first of all.
    h.entry(header::REFERRER_POLICY)
        .or_insert(axum::http::HeaderValue::from_static("same-origin"));
    resp
}

impl HubState {
    fn flash_key(headers: &HeaderMap) -> String {
        super::admin::cookie_from(headers.get(header::COOKIE).and_then(|v| v.to_str().ok()))
            .unwrap_or_default()
    }

    /// Leave a message for the next page this session renders, and only this session.
    pub fn set_flash(&self, headers: &HeaderMap, outcome: Result<String, String>) {
        if let Ok(mut f) = self.flash.lock() {
            // Messages nobody came back for do not pile up.
            if f.len() >= 64 {
                f.clear();
            }
            f.insert(Self::flash_key(headers), outcome);
        }
    }

    /// Taken, not read: a message about what just happened should not survive a refresh.
    pub fn take_flash(&self, headers: &HeaderMap) -> Option<Result<String, String>> {
        self.flash
            .lock()
            .ok()
            .and_then(|mut f| f.remove(&Self::flash_key(headers)))
    }

    /// The record, whatever an earlier request did to the lock.
    ///
    /// A panic while the mutex was held used to poison it, and from then on every page and
    /// every device's ingest answered 500 "poisoned lock" until the hub was restarted: one
    /// malformed licence took the whole hub down (2026-09-29). The record is SQLite, and a
    /// transaction interrupted by a panic is rolled back when it drops, so there is nothing
    /// half-written to protect by refusing. Kept as a `Result` so the call sites read as
    /// before; it is always `Ok`.
    pub fn hub(&self) -> Result<std::sync::MutexGuard<'_, HubStore>, String> {
        Ok(self.hub.lock().unwrap_or_else(|p| p.into_inner()))
    }
}

/// Whether this request came from the machine the hub runs on.
///
/// The page shows who is on the network and can install a licence, and the hub binds an
/// address the whole network can reach. Rather than invent a sign-in for this slice, the
/// rule is that you have to be at the machine: a rule with an obvious shape, which cannot be
/// misconfigured. A networked view can come later behind the admin role that already exists.
///
/// 2026-09-29: a loopback peer alone is not enough. A browser on this machine that opened
/// `attacker.example`, whose name then resolves to 127.0.0.1 (DNS rebinding), connects from
/// loopback too, and before anybody had set a password that was enough to claim the hub:
/// `curl -H 'Host: evil.example' -d 'password=x&again=x' 127.0.0.1:<port>/claim` answered 303
/// with a session. The one thing such a page cannot change is the name it carries, so the
/// `Host` has to be a loopback name as well. A reverse proxy on the same machine now counts
/// as the network it forwards, which is what it is.
///
/// S16 (2026-11-10, again 2026-11-19): a proxy that does not rewrite `Host` (nginx without
/// `proxy_set_header Host`) sends exactly the loopback name, and every visitor behind it was
/// "at the machine" and could claim an unclaimed hub. A request that carries a forwarding
/// header came through a proxy and is never local.
pub(crate) fn at_the_machine(who: &std::net::SocketAddr, headers: &HeaderMap) -> bool {
    let forwarded = [
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-host",
        "x-real-ip",
    ]
    .iter()
    .any(|h| headers.contains_key(*h));
    !forwarded && who.ip().is_loopback() && host_is_loopback(host_of(headers).as_deref())
}

/// The `Host` a request names, without the port.
fn host_of(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::HOST)?.to_str().unwrap_or("\u{fffd}");
    let name = if let Some(rest) = raw.strip_prefix('[') {
        // [::1]:port
        rest.split(']').next().unwrap_or(rest).to_string()
    } else {
        raw.rsplit_once(':').map_or(raw, |(h, _)| h).to_string()
    };
    Some(name.to_ascii_lowercase())
}

/// No `Host` at all is a program speaking HTTP/1.0 by hand, not a browser: DNS rebinding needs
/// a browser, and a browser always sends one. A literal loopback address cannot be rebound.
fn host_is_loopback(host: Option<&str>) -> bool {
    match host {
        None => true,
        Some(h) => {
            h == "localhost"
                || h.parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        }
    }
}

/// Every state-changing request that a browser sends has to come from this hub's own page.
///
/// The same rule as `serve` (see `serve/origin.rs`), with the hub's own name taken from the
/// request: a hub is reached under whatever name the network gives it. An `Origin` that is
/// not that name, or a `Sec-Fetch-Site` that is not `same-origin`/`none`, is another website
/// asking the visitor's browser to post a form here. Devices and scripts send neither header
/// and are unaffected.
pub(crate) async fn browser_guard(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let headers = req.headers();
    let owned = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let (origin, site, host) = (
        owned(header::ORIGIN.as_str()),
        owned("sec-fetch-site"),
        owned(header::HOST.as_str()),
    );
    let ours: Vec<String> = host
        .iter()
        .flat_map(|h| [format!("http://{h}"), format!("https://{h}")])
        .collect();
    match crate::serve::origin::allowed(req.method(), origin.as_deref(), site.as_deref(), &ours) {
        Ok(()) => next.run(req).await,
        Err(why) => (StatusCode::FORBIDDEN, why).into_response(),
    }
}

const ELSEWHERE: &str = "This hub has not been set up yet. Open it on the machine it runs \
     on to set the administrator password. Devices deliver to /api/v1/ingest as usual.";

/// Why a password was refused on an unencrypted hub, and what to do instead.
///
/// It names both ways out, because the operator who reads this may not be the one who can
/// take the second: signing in at the machine works today, a certificate is a change to how
/// the hub is started.
const PLAINTEXT: &str = "This hub is not encrypted, so a password typed here would travel \
     across the network in the clear. Sign in on the machine the hub runs on, or start it \
     with --tls-cert and --tls-key and come back over https (docs/HUB.md). Devices go on \
     delivering to /api/v1/ingest either way.";

/// Whether a password may be typed into this hub from where this request came from.
///
/// Encrypted: from anywhere, which is the entire reason the page has a password. Not
/// encrypted: only from the machine itself, where nothing goes over a wire at all.
fn password_may_travel(state: &HubState, headers: &HeaderMap, from: &std::net::SocketAddr) -> bool {
    state.encrypted || at_the_machine(from, headers)
}

/// What a caller is allowed to see.
enum Who {
    /// Signed in, or at the machine before anybody has claimed it.
    Admin,
    /// Nobody has set a password yet and this caller is at the machine.
    MayClaim,
    /// Not signed in. Show the door.
    Stranger,
    /// Nobody has set a password and this caller is not at the machine.
    TooEarly,
}

/// Who a session cookie belongs to *now*.
///
/// A session remembers who signed in and with which role, and slides for twelve hours. It used
/// to be believed for all of them: after `hub principal revoke`, the revoked person's open
/// session still passed the admin check (`POST /devices` answered 303), and a role changed
/// in the record did not reach a session already open (2026-09-29). A principal's session is
/// now checked against the record on every request: gone or revoked closes it, and the role
/// is the one the record holds. The hub's own administrator has no record row to check.
#[cfg(test)]
pub(crate) fn session_who_for_tests(state: &HubState, token: &str) -> Option<super::admin::Who> {
    session_who(state, token)
}

fn session_who(state: &HubState, token: &str) -> Option<super::admin::Who> {
    let hub = state.hub().ok()?;
    session_who_in(state, token, &hub)
}

/// [`session_who`] for a caller that already holds the record. Taking the lock a second time
/// on the same thread would wait for itself.
fn session_who_in(
    state: &HubState,
    token: &str,
    hub: &super::store::HubStore,
) -> Option<super::admin::Who> {
    let who = state.sessions.who(token, jiff::Timestamp::now())?;
    if who == super::admin::Who::Admin {
        // S18: `hub admin reset` changed the password in the record; the cookies of the old
        // one end here rather than staying good for as long as somebody keeps using them.
        let stored = super::admin::stored_password(hub);
        if !state.sessions.admin_still_holds(token, stored.as_deref()) {
            state.sessions.close(token);
            return None;
        }
        return Some(who);
    }
    let super::admin::Who::Principal { id, .. } = &who else {
        return Some(who);
    };
    let current = hub
        .principals()
        .ok()
        .and_then(|all| all.into_iter().find(|p| &p.id == id));
    match current {
        // A credential that ran out ends the sessions opened with it, as revoking does.
        Some(p) if p.is_active() && p.expired_at(jiff::Timestamp::now()).is_none() => {
            Some(super::admin::Who::Principal {
                id: p.id,
                name: p.name,
                role: p.role,
            })
        }
        _ => {
            state.sessions.close(token);
            None
        }
    }
}

fn who(state: &HubState, headers: &HeaderMap, from: &std::net::SocketAddr) -> Who {
    let claimed = {
        match state.hub() {
            Ok(hub) => super::admin::is_claimed(&hub),
            Err(_) => true, // fail towards asking for a password
        }
    };
    if !claimed {
        // Before there is a password, being at the machine is the credential. Whoever is at
        // the console can read the record with any SQLite tool, so this grants nothing that
        // was not already theirs.
        return if at_the_machine(from, headers) {
            Who::MayClaim
        } else {
            Who::TooEarly
        };
    }
    let cookie =
        super::admin::cookie_from(headers.get(header::COOKIE).and_then(|v| v.to_str().ok()));
    // The role decides, not the mere existence of a session. A principal signs in through
    // the same login and gets the same cookie; asking only whether the cookie was live made
    // every signed-in editor, auditor and countersigner an administrator on every page and
    // form that asks this question — including the one that hands out bereich grants.
    match cookie.and_then(|t| session_who(state, &t)) {
        Some(super::admin::Who::Admin) => Who::Admin,
        Some(super::admin::Who::Principal { role, .. }) if role.administers() => Who::Admin,
        _ => Who::Stranger,
    }
}

fn html(body: String) -> Response {
    Html(body).into_response()
}

/// A failed password costs this much time. Not a lockout: locking out the administrator is
/// a way to take a hub away from its own operator. Enough that guessing over a network is
/// hopeless, little enough that a typo is not a punishment.
/// How many argon2 runs the server does at once. Each takes about 19 MiB and a core for a
/// moment; a flood of sign-ins waits here instead of taking the machine's memory and cores
/// from everything else.
const PASSWORD_CHECKS_AT_ONCE: usize = 2;

static PASSWORD_CHECKS: std::sync::LazyLock<tokio::sync::Semaphore> =
    std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(PASSWORD_CHECKS_AT_ONCE));

/// Check a password against a stored hash: off the async workers, without the record held,
/// and no more than `PASSWORD_CHECKS_AT_ONCE` at a time.
async fn password_check(stored: String, password: String) -> bool {
    let Ok(_permit) = PASSWORD_CHECKS.acquire().await else {
        return false;
    };
    tokio::task::spawn_blocking(move || super::admin::password_matches(&stored, &password))
        .await
        .unwrap_or(false)
}

/// Hash a new password under the same limit as `password_check`.
async fn password_hash(password: String) -> Result<String, String> {
    let _permit = PASSWORD_CHECKS.acquire().await.map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || super::admin::hash_password(&password))
        .await
        .map_err(|e| e.to_string())?
}

async fn stumble() {
    tokio::time::sleep(std::time::Duration::from_millis(
        super::admin::FAILURE_DELAY_MS,
    ))
    .await;
}

/// Put a refused password or credential in the hub's log, as far as the address's share of
/// the log allows. Never what was typed. A write that fails goes to the service log instead:
/// a refusal must not become a 500, and must not go unmentioned either.
fn refused_sign_in(
    state: &HubState,
    hub: &HubStore,
    from: &std::net::SocketAddr,
    what: serde_json::Value,
) {
    use super::attempts::Entry;
    let address = from.ip().to_canonical().to_string();
    let now = jiff::Timestamp::now().to_string();
    let written = match state
        .sign_in_refusals
        .refused(from.ip(), std::time::Instant::now())
    {
        Entry::Refusal => hub.record_sign_in_refusal(&address, what, &now).map(|_| ()),
        Entry::Quiet(left) => {
            super::service::log(&format!(
                "sign-in: more than {} refusals from {address}; the rest of this window is not \
                 recorded",
                super::attempts::MAX_RECORDED
            ));
            hub.record_sign_ins_unrecorded(&address, left.as_secs(), &now)
                .map(|_| ())
        }
        Entry::Nothing => Ok(()),
    };
    if let Err(e) = written {
        super::service::log(&format!("sign-in refusal from {address} not recorded: {e}"));
    }
}

async fn page(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    ConnectInfo(from): ConnectInfo<std::net::SocketAddr>,
) -> Response {
    match who(&state, &headers, &from) {
        Who::Admin => {}
        Who::MayClaim => return html(super::page::claim_page(None)),
        Who::TooEarly => return (StatusCode::FORBIDDEN, ELSEWHERE).into_response(),
        Who::Stranger => {
            // Signed in, just not as the operator: send them to the page that is theirs
            // rather than to a login form they have already filled in.
            return match signed_in(&state, &headers) {
                Some(w) => Redirect::to(home_for(&w)).into_response(),
                None => html(super::page::login_page(None)),
            };
        }
    }
    let hub = match state.hub() {
        Ok(h) => h,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("hub record unavailable: {e}"),
            )
                .into_response();
        }
    };
    // Taken, not read: a message about what just happened should not survive a refresh.
    let flash = state.take_flash(&headers);
    let view = super::page::View::gather(
        &hub,
        &state.record,
        state.port,
        state.encrypted,
        jiff::Timestamp::now(),
        flash,
    );
    Html(super::page::render(&view)).into_response()
}

#[derive(serde::Deserialize)]
pub struct ClaimForm {
    password: String,
    again: String,
}

/// Set the first password, from the machine itself.
async fn claim(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    ConnectInfo(from): ConnectInfo<std::net::SocketAddr>,
    Form(form): Form<ClaimForm>,
) -> Response {
    if !at_the_machine(&from, &headers) {
        return (StatusCode::FORBIDDEN, ELSEWHERE).into_response();
    }
    let hub = match state.hub() {
        Ok(h) => h,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    // Checked again here and not only in the browser: a form is a suggestion, and the
    // second field exists so a typo does not lock somebody out of their own hub.
    if super::admin::is_claimed(&hub) {
        return html(super::page::login_page(Some(
            "This hub already has a password.",
        )));
    }
    if form.password != form.again {
        return html(super::page::claim_page(Some("The two did not match.")));
    }
    match super::admin::set_password(&hub, &form.password) {
        Ok(()) => {
            drop(hub);
            let token = state.sessions.open(jiff::Timestamp::now());
            // Straight in, rather than showing the sign-in form to somebody who has just
            // proved who they are twice.
            (
                [(
                    header::SET_COOKIE,
                    super::admin::set_cookie(&token, state.encrypted),
                )],
                Redirect::to("/"),
            )
                .into_response()
        }
        Err(e) => html(super::page::claim_page(Some(&e))),
    }
}

#[derive(serde::Deserialize)]
pub struct LoginForm {
    password: String,
}

async fn login(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    ConnectInfo(from): ConnectInfo<std::net::SocketAddr>,
    Form(form): Form<LoginForm>,
) -> Response {
    // Before the password is looked at, not after: a hub that checks first and refuses
    // afterwards has already been told the password by the time it objects.
    if !password_may_travel(&state, &headers, &from) {
        return (StatusCode::FORBIDDEN, PLAINTEXT).into_response();
    }
    // N2/S18: past the cap of recorded refusals an address waits, and is answered 429
    // without the password being looked at. The attempt still counts.
    let now = std::time::Instant::now();
    if let Some(left) = state.sign_in_refusals.wait(from.ip(), now) {
        let _ = state.sign_in_refusals.refused(from.ip(), now);
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, left.as_secs().to_string())],
            format!(
                "Too many refused sign-ins from this address. Try again in {} s.",
                left.as_secs()
            ),
        )
            .into_response();
    }
    // Two kinds of caller arrive at the same box: the administrator with the hub password,
    // and a person with the credential `hub principal add` printed for them. Tried in that
    // order, and the refusal is the same sentence either way — saying which one nearly
    // worked would tell an unknown caller what kind of secret they are holding.
    //
    // The record is held only to read the stored hash. The check itself runs outside it:
    // under the lock, every guess anybody on the network sent held up every device's push
    // and every page for the length of an argon2 run.
    let stored = match state.hub() {
        Ok(hub) => super::admin::stored_password(&hub),
        Err(_) => None,
    };
    let admin = match stored {
        Some(stored) => password_check(stored, form.password.clone()).await,
        None => false,
    };
    let who = if admin {
        Some(super::admin::Who::Admin)
    } else {
        match state.hub() {
            Ok(hub) => match hub.principal_by_token(&form.password) {
                Ok(Some(p)) if p.is_active() && p.expired_at(jiff::Timestamp::now()).is_none() => {
                    Some(super::admin::Who::Principal {
                        id: p.id.clone(),
                        name: p.name.clone(),
                        role: p.role,
                    })
                }
                // Ran out. The same sentence to the caller, and its own reason in the log.
                Ok(Some(p)) if p.is_active() => {
                    refused_sign_in(
                        &state,
                        &hub,
                        &from,
                        json!({ "form": "sign-in", "credential": "expired",
                                    "principal": p.id, "name": p.name,
                                    "expired_at": p.expires_at }),
                    );
                    None
                }
                // The caller hears the same sentence either way. The log does not: a
                // credential that was withdrawn and is still being tried is the one
                // refusal the operator most needs to see, and whose it was.
                Ok(Some(p)) => {
                    refused_sign_in(
                        &state,
                        &hub,
                        &from,
                        json!({ "form": "sign-in", "credential": "withdrawn",
                                    "principal": p.id, "name": p.name }),
                    );
                    None
                }
                _ => {
                    refused_sign_in(
                        &state,
                        &hub,
                        &from,
                        json!({ "form": "sign-in", "credential": "unknown" }),
                    );
                    None
                }
            },
            Err(_) => None,
        }
    };
    let Some(who) = who else {
        stumble().await;
        return html(super::page::login_page(Some(
            "That is not the password or a credential this hub knows.",
        )));
    };
    let home = home_for(&who);
    let is_admin = who == super::admin::Who::Admin;
    let token = state.sessions.open_as(jiff::Timestamp::now(), who);
    if is_admin
        && let Ok(hub) = state.hub()
        && let Some(s) = super::admin::stored_password(&hub)
    {
        state.sessions.bind_admin(&token, &s);
    }
    (
        [(
            header::SET_COOKIE,
            super::admin::set_cookie(&token, state.encrypted),
        )],
        Redirect::to(home),
    )
        .into_response()
}

/// The sign-in page as a page.
///
/// `/login` was a POST target and nothing else, so the two redirects that send an
/// unauthenticated visitor there answered 405. A person who followed one saw a bare method
/// error from a program that had just decided, correctly, that they should sign in.
async fn login_page() -> Response {
    html(super::page::login_page(None))
}

async fn logout(State(state): State<Arc<HubState>>, headers: HeaderMap) -> Response {
    if let Some(t) =
        super::admin::cookie_from(headers.get(header::COOKIE).and_then(|v| v.to_str().ok()))
    {
        state.sessions.close(&t);
    }
    (
        [(
            header::SET_COOKIE,
            super::admin::clear_cookie(state.encrypted),
        )],
        Redirect::to("/"),
    )
        .into_response()
}

#[derive(serde::Deserialize)]
pub struct PasswordForm {
    current: String,
    password: String,
    again: String,
}

async fn change_password(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    ConnectInfo(from): ConnectInfo<std::net::SocketAddr>,
    Form(form): Form<PasswordForm>,
) -> Response {
    if !matches!(who(&state, &headers, &from), Who::Admin) {
        return html(super::page::login_page(None));
    }
    // The form carries the current password and the new one, so the same rule applies here
    // as at sign-in. Reachable only with a session, which over plain text can only have been
    // opened at the machine — belt and braces, and it costs one comparison.
    if !password_may_travel(&state, &headers, &from) {
        return (StatusCode::FORBIDDEN, PLAINTEXT).into_response();
    }
    // Both argon2 runs, the check of the current password and the hash of the new one, are
    // done without the record held, as at sign-in.
    let stored = match state.hub() {
        Ok(hub) => super::admin::stored_password(&hub),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let current_ok = match stored.clone() {
        Some(s) => password_check(s, form.current.clone()).await,
        None => false,
    };
    let outcome = if !current_ok {
        // The current one, even though the session already proves who this is: a cookie left
        // open on a shared machine should not be enough to change the password on it.
        // A session and a wrong password: an open cookie on somebody else's desk, or a
        // typo. Either way it goes on record like a refused sign-in.
        if let Ok(hub) = state.hub() {
            refused_sign_in(
                &state,
                &hub,
                &from,
                json!({ "form": "password-change", "credential": "unknown" }),
            );
        }
        Err("The current password is not right.".to_string())
    } else if form.password != form.again {
        Err("The two new ones did not match.".to_string())
    } else {
        match password_hash(form.password.clone()).await {
            Err(e) => Err(e),
            Ok(hash) => match state.hub() {
                Err(e) => Err(e),
                // Changed by somebody else while this one was being hashed: the current
                // password this request proved is no longer the current one.
                Ok(hub) if super::admin::stored_password(&hub) != stored => {
                    Err("The password was changed meanwhile. Try again.".to_string())
                }
                Ok(hub) => hub
                    .set_setting("admin_password", &hash)
                    .map(|()| {
                        // Every other administrator session ends with the old password. This
                        // one stays: it has just proved the current password, and signing it
                        // out would only ask for the new one a second later.
                        let mine = super::admin::cookie_from(
                            headers.get(header::COOKIE).and_then(|v| v.to_str().ok()),
                        );
                        state.sessions.close_admin_except(mine.as_deref());
                        if let Some(mine) = mine.as_deref() {
                            state.sessions.bind_admin(mine, &hash);
                        }
                        "The password has been changed. Other administrator sessions were \
                         signed out."
                            .to_string()
                    })
                    .map_err(|e| e.to_string()),
            },
        }
    };
    if outcome.is_err() {
        stumble().await;
    }
    state.set_flash(&headers, outcome);
    Redirect::to("/").into_response()
}

#[derive(serde::Deserialize)]
pub struct LicenceForm {
    #[serde(default)]
    text: String,
    #[serde(default)]
    use_found: String,
}

/// Install a licence from the page: the file lying next to the record, or pasted text.
async fn install_licence(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    ConnectInfo(from): ConnectInfo<std::net::SocketAddr>,
    Form(form): Form<LicenceForm>,
) -> Response {
    if !matches!(who(&state, &headers, &from), Who::Admin) {
        return html(super::page::login_page(None));
    }
    let outcome = {
        let hub = match state.hub() {
            Ok(h) => h,
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        };
        if form.use_found.is_empty() {
            install_text(&hub, &form.text)
        } else {
            let dir = state
                .record
                .parent()
                .unwrap_or(std::path::Path::new("."))
                .to_path_buf();
            match super::service::adopt_dropped_licence(&hub, &dir) {
                super::service::Dropped::Installed(m) => Ok(m),
                super::service::Dropped::Unchanged => {
                    Ok("That licence is already installed.".into())
                }
                super::service::Dropped::Problem(m) => Err(m),
                super::service::Dropped::None => Err("The file is no longer there.".into()),
            }
        }
    };
    state.set_flash(&headers, outcome);
    // Redirect rather than render, so a refresh does not install anything a second time.
    Redirect::to("/").into_response()
}

#[derive(serde::Deserialize)]
pub struct DeviceForm {
    name: String,
    #[serde(default)]
    hub_url: String,
    /// Empty for a token without an end.
    #[serde(default)]
    expires: String,
}

/// Register a machine and write its invitation next to the record.
///
/// Written to a file rather than shown on the page: the token is in it, the file is what the
/// other machine needs, and a token read off a screen gets retyped wrongly. The page says
/// where it went; copying a file is something anybody can do.
async fn add_device(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    ConnectInfo(from): ConnectInfo<std::net::SocketAddr>,
    Form(form): Form<DeviceForm>,
) -> Response {
    if !matches!(who(&state, &headers, &from), Who::Admin) {
        return html(super::page::login_page(None));
    }
    let outcome = {
        let hub = match state.hub() {
            Ok(h) => h,
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        };
        register(
            &hub,
            &state.record,
            form.name.trim(),
            form.hub_url.trim(),
            form.expires.trim(),
        )
    };
    state.set_flash(&headers, outcome);
    Redirect::to("/").into_response()
}

/// The invitation the page hands out for a device registered there.
///
/// Version 2 with the pin, as `hub add --invite` and the fleet invitations write it. This one
/// was version 1 without, so a hub serving its own certificate could not be reached from a
/// machine invited through the page. A client of either version reads a version 2 file.
fn web_invitation(
    hub: &HubStore,
    device: &super::store::Device,
    token: &str,
    hub_url: &str,
) -> serde_json::Value {
    json!({
        "kind": "cyberbrain.hub.invitation",
        "version": 2,
        "device": device.id,
        "name": device.name,
        "token": token,
        "hub_url": if hub_url.is_empty() { serde_json::Value::Null } else { json!(hub_url) },
        "inference_url": serde_json::Value::Null,
        "hub_cert_sha256": super::pin_to_offer(hub),
    })
}

/// Write an invitation into `invitations/` next to the record and return where it went.
fn write_invitation(
    record: &std::path::Path,
    device: &str,
    text: &str,
) -> Result<std::path::PathBuf, String> {
    let dir = record
        .parent()
        .unwrap_or(std::path::Path::new("."))
        .join("invitations");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
    // Named after the device, not after the person's choice of name, so two machines called
    // "laptop" do not overwrite each other's token.
    let path = dir.join(format!("{device}.json"));
    // Owner-only from the start: the token is in it.
    super::client::write_owner_only(&path, &format!("{text}\n"))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(path)
}

fn register(
    hub: &HubStore,
    record: &std::path::Path,
    name: &str,
    hub_url: &str,
    expires: &str,
) -> Result<String, String> {
    if name.is_empty() {
        return Err("A machine needs a name.".into());
    }
    let expires_at = (!expires.is_empty())
        .then(|| crate::expiry::parse(expires, jiff::Timestamp::now()))
        .transpose()
        .map_err(|e| e.to_string())?;
    // The same seat check the command does, and for the same reason: a device that is
    // allowed to register and then refused every night looks registered and collects
    // nothing, which is the worst of both.
    let state = LicenceState::read(hub, jiff::Timestamp::now());
    match state.seats() {
        None => return Err(format!("{} No device can be registered.", state.line())),
        Some(seats) => {
            let active = hub.seats_in_use().map_err(|e| e.to_string())?;
            if active >= seats {
                return Err(format!(
                    "The licence covers {seats} seat(s) and {active} are in use. Revoke a \
                     machine that is gone, or extend the licence — its rows are kept either \
                     way."
                ));
            }
        }
    }

    let (device, token) = hub
        .add_device_until(
            name,
            &jiff::Timestamp::now().to_string(),
            expires_at.as_deref(),
        )
        .map_err(|e| e.to_string())?;
    let invitation = web_invitation(hub, &device, &token, hub_url);
    let text = serde_json::to_string_pretty(&invitation).map_err(|e| e.to_string())?;

    let path = write_invitation(record, &device.id, &text)?;

    Ok(format!(
        "{name} registered. Its invitation is at {} — it carries the token, so hand it over \
         the way you would a password and delete it once that machine is set up.{}",
        path.display(),
        if hub_url.is_empty() {
            " No address was given, so the machine will still have to be told where to \
             deliver."
        } else {
            ""
        }
    ))
}

fn install_text(hub: &HubStore, text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Nothing was pasted.".into());
    }
    let signed = super::licence::parse(text).map_err(|e| e.to_string())?;
    hub.set_licence(text).map_err(|e| e.to_string())?;
    let l = signed.licence();
    Ok(format!(
        "Installed: {}, {} seat(s), until {}.",
        l.customer, l.seats, l.valid_until
    ))
}

async fn health() -> impl IntoResponse {
    Json(json!({ "role": "hub", "version": env!("CARGO_PKG_VERSION") }))
}

/// Bearer token, or nothing. Deliberately strict about the scheme rather than accepting a
/// bare token as well: two accepted spellings is two things to get wrong later.
fn bearer(headers: &HeaderMap) -> Option<String> {
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    v.strip_prefix("Bearer ").map(|t| t.trim().to_string())
}

/// The client's version, for the fleet view. A header rather than part of the bundle: the
/// bundle is evidence and its shape is fixed, while this is operational chatter.
fn client_machine(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-cyberbrain-machine")?
        .to_str()
        .ok()
        .and_then(super::normalise_machine)
}

fn client_version(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-cyberbrain-version")?
        .to_str()
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.len() <= 64)
}

#[derive(serde::Deserialize)]
struct GrantForm {
    device: String,
    bereich: String,
    direction: String,
    reason: String,
}

/// Grant a bereich from the administrator's page. The same checks as the command, because
/// a form is not a second, more forgiving way in: an empty reason is refused here too.
async fn add_grant(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    ConnectInfo(from): ConnectInfo<std::net::SocketAddr>,
    Form(form): Form<GrantForm>,
) -> Response {
    if !matches!(who(&state, &headers, &from), Who::Admin) {
        return html(super::page::login_page(None));
    }
    let now = jiff::Timestamp::now().to_string();
    let Ok(hub) = state.hub() else {
        return (StatusCode::INTERNAL_SERVER_ERROR, PLAINTEXT).into_response();
    };
    let problem = (|| -> Result<(), String> {
        cyberbrain_core::frontmatter::validate_bereich(&form.bereich)
            .map_err(|r| format!("bereich: {r}"))?;
        if form.reason.trim().is_empty() {
            return Err("a grant needs a reason: it is what an auditor reads later".into());
        }
        let dir =
            super::sync_access::Direction::parse(&form.direction).map_err(|e| e.to_string())?;
        let id = format!("bg_{}", cyberbrain_core::NoteId::generate());
        hub.grant_bereich(
            &id,
            &form.device,
            &form.bereich,
            dir,
            form.reason.trim(),
            "hub-page",
            &now,
        )
        .map_err(|e| e.to_string())?;
        let _ = hub.record(
            "hub-page",
            "grant.added",
            json!({
                "id": id, "device": form.device, "bereich": form.bereich,
                "direction": dir.as_str(), "reason": form.reason.trim(),
            }),
            &now,
        );
        Ok(())
    })();
    match problem {
        Ok(()) => Redirect::to("/").into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

// ---- people and fleet invitations (F24) ---------------------------------------------------
//
// What `hub principal` and `hub invite` do, from the administrator's page, with the same
// rights: an administrator, and every step in the hub's own log. One difference, on purpose:
// the page makes auditors and editors only. A countersigner or another administrator made
// from the page would be made by the person whose acts they are there to sign, from
// anywhere on the network; that stays with the command, at the machine.

#[derive(serde::Deserialize)]
pub struct PrincipalForm {
    name: String,
    role: String,
    /// Empty for a credential without an end.
    #[serde(default)]
    expires: String,
}

/// Answer a form on the administrator's page: back to the page with what happened, or a 400
/// with why not, as the grant form does.
fn page_outcome(
    state: &HubState,
    headers: &HeaderMap,
    outcome: Result<String, String>,
) -> Response {
    match outcome {
        Ok(text) => {
            state.set_flash(headers, Ok(text));
            Redirect::to("/").into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

async fn add_principal(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    ConnectInfo(from): ConnectInfo<std::net::SocketAddr>,
    Form(form): Form<PrincipalForm>,
) -> Response {
    use super::access::Role;
    if !matches!(who(&state, &headers, &from), Who::Admin) {
        return html(super::page::login_page(None));
    }
    let outcome = (|| -> Result<String, String> {
        let role = Role::parse(form.role.trim()).map_err(|e| e.to_string())?;
        if !matches!(role, Role::Auditor | Role::Editor) {
            return Err(format!(
                "A {} is not made from this page. The people who sign are made at the hub's \
                 machine: `cyberbrain hub principal add --role {} <name>`.",
                role.as_str(),
                role.as_str()
            ));
        }
        let name = form.name.trim();
        if name.is_empty() {
            return Err("A person needs a name.".into());
        }
        let now = jiff::Timestamp::now();
        let expires = form.expires.trim();
        let expires_at = (!expires.is_empty())
            .then(|| crate::expiry::parse(expires, now))
            .transpose()
            .map_err(|e| e.to_string())?;
        let hub = state.hub()?;
        let (p, token) = hub
            .add_principal_until(name, role, &now.to_string(), expires_at.as_deref())
            .map_err(|e| e.to_string())?;
        // The credential once, here, the way the command prints it once. The record keeps a
        // hash; the page never shows it again.
        Ok(format!(
            "{} registered as {} ({}). Credential, shown once: {token}",
            p.name,
            p.role.as_str(),
            p.id
        ))
    })();
    page_outcome(&state, &headers, outcome)
}

async fn revoke_principal(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    ConnectInfo(from): ConnectInfo<std::net::SocketAddr>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    if !matches!(who(&state, &headers, &from), Who::Admin) {
        return html(super::page::login_page(None));
    }
    let outcome = (|| -> Result<String, String> {
        let hub = state.hub()?;
        if hub
            .revoke_principal(&id, &jiff::Timestamp::now().to_string())
            .map_err(|e| e.to_string())?
        {
            Ok(format!("{id} may no longer act."))
        } else {
            Err(format!("{id} is unknown or was already withdrawn."))
        }
    })();
    page_outcome(&state, &headers, outcome)
}

#[derive(serde::Deserialize)]
pub struct BereichForm {
    bereich: String,
}

async fn assign_bereich(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    ConnectInfo(from): ConnectInfo<std::net::SocketAddr>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Form(form): Form<BereichForm>,
) -> Response {
    if !matches!(who(&state, &headers, &from), Who::Admin) {
        return html(super::page::login_page(None));
    }
    let outcome = (|| -> Result<String, String> {
        let bereich = form.bereich.trim();
        cyberbrain_core::frontmatter::validate_bereich(bereich)
            .map_err(|r| format!("bereich `{bereich}`: {r}"))?;
        let hub = state.hub()?;
        // The same rule as the command: only an editor is given bereiche, because reading
        // note text is not part of the other roles.
        match hub
            .principals()
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|p| p.id == id)
        {
            None => return Err(format!("no person {id}")),
            Some(p) if !p.is_active() => return Err(format!("{} was withdrawn", p.name)),
            Some(p) if p.role != super::access::Role::Editor => {
                return Err(format!(
                    "{} is {}, not an editor. Only an editor is given bereiche.",
                    p.name,
                    p.role.as_str()
                ));
            }
            Some(_) => {}
        }
        let now = jiff::Timestamp::now().to_string();
        hub.assign_bereich(&id, bereich, "hub-page", &now)
            .map_err(|e| e.to_string())?;
        hub.record(
            "hub-page",
            "principal.assigned",
            json!({ "principal": id, "bereich": bereich }),
            &now,
        )
        .map_err(|e| e.to_string())?;
        Ok(format!(
            "{id} is written down for {bereich}. It takes effect when a countersigner signs it \
             (on /requests, or `cyberbrain hub principal approve`)."
        ))
    })();
    page_outcome(&state, &headers, outcome)
}

async fn unassign_bereich(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    ConnectInfo(from): ConnectInfo<std::net::SocketAddr>,
    axum::extract::Path((id, bereich)): axum::extract::Path<(String, String)>,
) -> Response {
    if !matches!(who(&state, &headers, &from), Who::Admin) {
        return html(super::page::login_page(None));
    }
    let outcome = (|| -> Result<String, String> {
        let hub = state.hub()?;
        let now = jiff::Timestamp::now().to_string();
        if !hub
            .unassign_bereich(&id, &bereich)
            .map_err(|e| e.to_string())?
        {
            return Err(format!("{id} was not responsible for {bereich}."));
        }
        hub.record(
            "hub-page",
            "principal.unassigned",
            json!({ "principal": id, "bereich": bereich }),
            &now,
        )
        .map_err(|e| e.to_string())?;
        Ok(format!("{id} no longer sees conflicts in {bereich}."))
    })();
    page_outcome(&state, &headers, outcome)
}

#[derive(serde::Deserialize)]
pub struct EnrolmentCodeForm {
    label: String,
    max_uses: i64,
    /// A period, as `hub invite create --expires` takes it: P14D, P2M.
    expires: String,
    #[serde(default)]
    hub_url: String,
}

/// A fleet invitation from the page, written next to the record like a device invitation:
/// the file is the credential for every project it enrols, so it is a file, owner-only, and
/// the page says where it is rather than showing the code.
async fn add_enrolment_code(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    ConnectInfo(from): ConnectInfo<std::net::SocketAddr>,
    Form(form): Form<EnrolmentCodeForm>,
) -> Response {
    if !matches!(who(&state, &headers, &from), Who::Admin) {
        return html(super::page::login_page(None));
    }
    let outcome = (|| -> Result<String, String> {
        let hub = state.hub()?;
        let (row, code) = hub
            .create_enrolment_code(
                form.label.trim(),
                form.max_uses,
                form.expires.trim(),
                "hub-page",
                &jiff::Timestamp::now().to_string(),
            )
            .map_err(|e| e.to_string())?;
        let hub_url = form.hub_url.trim();
        let invitation = json!({
            "kind": super::client::FLEET_INVITATION_KIND,
            "version": 1,
            "code": code,
            "label": row.label,
            "hub_url": if hub_url.is_empty() { serde_json::Value::Null } else { json!(hub_url) },
            "inference_url": serde_json::Value::Null,
            "hub_cert_sha256": super::pin_to_offer(&hub),
            "expires_at": row.expires_at,
        });
        let text = serde_json::to_string_pretty(&invitation).map_err(|e| e.to_string())?;
        let path = write_invitation(&state.record, &row.id, &text)?;
        Ok(format!(
            "Fleet invitation {} ({}) is at {}. It enrols up to {} project(s) until {}; hand \
             it out the way you would a password and withdraw it once the rollout is done.",
            row.id,
            row.label,
            path.display(),
            row.max_uses,
            row.expires_at
        ))
    })();
    page_outcome(&state, &headers, outcome)
}

async fn revoke_enrolment_code(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    ConnectInfo(from): ConnectInfo<std::net::SocketAddr>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    if !matches!(who(&state, &headers, &from), Who::Admin) {
        return html(super::page::login_page(None));
    }
    let outcome = (|| -> Result<String, String> {
        let hub = state.hub()?;
        if hub
            .revoke_enrolment_code(&id, "hub-page", &jiff::Timestamp::now().to_string())
            .map_err(|e| e.to_string())?
        {
            Ok(format!(
                "{id} withdrawn. The projects it enrolled stay; nobody further gets in with it."
            ))
        } else {
            Err(format!(
                "{id}: no such invitation, or it was already withdrawn."
            ))
        }
    })();
    page_outcome(&state, &headers, outcome)
}

async fn revoke_grant(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    ConnectInfo(from): ConnectInfo<std::net::SocketAddr>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    if !matches!(who(&state, &headers, &from), Who::Admin) {
        return html(super::page::login_page(None));
    }
    let now = jiff::Timestamp::now().to_string();
    if let Ok(hub) = state.hub()
        && hub.revoke_grant(&id, &now).unwrap_or(false)
    {
        let _ = hub.record("hub-page", "grant.revoked", json!({ "id": id }), &now);
    }
    Redirect::to("/").into_response()
}

/// Only an editor sees this page, and only their own bereiche. Both halves of that are
/// checked here rather than in the template: a page that decides its own audience is one
/// mistake away from showing everything.
fn signed_in(state: &HubState, headers: &HeaderMap) -> Option<super::admin::Who> {
    // `admin::Who` and the `Who` in this module are different questions: this one is about
    // whose session it is, that one about the page a visitor gets.
    let token =
        super::admin::cookie_from(headers.get(header::COOKIE).and_then(|v| v.to_str().ok()))?;
    session_who(state, &token)
}

/// Where somebody belongs after signing in, and where `/` sends them.
///
/// Every role has one page that is theirs. Before this they all landed on `/`, which is the
/// operator's page, so an editor signed in successfully and was shown the login form again —
/// a dead end that looked exactly like a wrong password.
fn home_for(who: &super::admin::Who) -> &'static str {
    use super::access::Role;
    match who {
        super::admin::Who::Admin => "/",
        super::admin::Who::Principal { role, .. } => match role {
            Role::Admin => "/",
            Role::Editor => "/conflicts",
            Role::Auditor | Role::Countersigner => "/requests",
        },
    }
}

fn editor_of(state: &HubState, headers: &HeaderMap) -> Option<(String, String)> {
    match signed_in(state, headers)? {
        super::admin::Who::Principal {
            id,
            name,
            role: super::access::Role::Editor,
        } => Some((id, name)),
        _ => None,
    }
}

async fn get_conflicts(State(state): State<Arc<HubState>>, headers: HeaderMap) -> Response {
    let Some((id, name)) = editor_of(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    let Ok(hub) = state.hub() else {
        return (StatusCode::INTERNAL_SERVER_ERROR, PLAINTEXT).into_response();
    };
    match hub.conflicts_for_principal(&id) {
        Ok(list) => Html(super::page::conflicts_page(&name, &list)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("cannot read conflicts: {e}"),
        )
            .into_response(),
    }
}

#[derive(serde::Deserialize)]
struct TakeForm {
    take: String,
}

async fn post_conflict(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    axum::extract::Path(cid): axum::extract::Path<String>,
    Form(form): Form<TakeForm>,
) -> Response {
    let Some((pid, pname)) = editor_of(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    let now = jiff::Timestamp::now().to_string();
    let Ok(hub) = state.hub() else {
        return (StatusCode::INTERNAL_SERVER_ERROR, PLAINTEXT).into_response();
    };
    // Checked against this person's bereiche, not against the id alone. Otherwise a
    // guessed id would settle a conflict in a department somebody has nothing to do with.
    match hub.conflict_for_principal(&pid, &cid) {
        Ok(Some(_)) => {}
        _ => return Redirect::to("/conflicts").into_response(),
    }
    let take_offered = form.take == "offered";
    let resolved = match hub.resolve_conflict(&cid, take_offered, &now) {
        Ok(done) => done,
        // Said, not swallowed: the usual reason is that the held version changed since the
        // conflict was raised, and the person has to look again before deciding.
        Err(e) => {
            return (
                StatusCode::CONFLICT,
                Html(format!(
                    "<p>{}</p><p><a href=\"/conflicts\">Back to the conflicts</a></p>",
                    super::page::esc(&e.to_string())
                )),
            )
                .into_response();
        }
    };
    if resolved {
        let _ = hub.record(
            &pid,
            "conflict.resolved",
            json!({
                "id": cid,
                "by": pname,
                "took": if take_offered { "offered" } else { "held" },
            }),
            &now,
        );
    }
    Redirect::to("/conflicts").into_response()
}

/// Hand a device the notes it may read. A GET, because it changes nothing here: the hub
/// answers what it holds and the device decides what to keep.
async fn post_fetch(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    // POST rather than GET only because this is the transport that is already gated,
    // pinned and audited. It changes nothing on the hub.
    let since = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.get("since").and_then(|s| s.as_str()).map(str::to_string));
    let token = bearer(&headers);
    let hub = match state.hub() {
        Ok(h) => h,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("hub record unavailable: {e}") })),
            )
                .into_response();
        }
    };
    match super::fetch_notes(&hub, token.as_deref(), since.as_deref()) {
        Ok(f) => (StatusCode::OK, Json(json!(f))).into_response(),
        Err(refusal) => {
            let code = match &refusal {
                Refusal::NotAuthorised(_) => StatusCode::UNAUTHORIZED,
                _ => StatusCode::BAD_REQUEST,
            };
            (code, Json(json!({ "error": refusal.to_string() }))).into_response()
        }
    }
}

/// Erase one note. Not behind the same setting as delivery: withdrawing content must work
/// even where sharing has since been switched off.
async fn post_erase(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let token = bearer(&headers);
    let now = jiff::Timestamp::now().to_string();
    let mut hub = match state.hub() {
        Ok(h) => h,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("hub record unavailable: {e}") })),
            )
                .into_response();
        }
    };
    match super::erase_note(&mut hub, token.as_deref(), &body, &now) {
        Ok(c) => (StatusCode::OK, Json(json!(c))).into_response(),
        Err(refusal) => {
            let code = match &refusal {
                Refusal::NotAuthorised(_) => StatusCode::UNAUTHORIZED,
                _ => StatusCode::BAD_REQUEST,
            };
            (code, Json(json!({ "error": refusal.to_string() }))).into_response()
        }
    }
}

/// Take a delivery of notes. Same authentication as `post_ingest`, different cargo, and a
/// per-note answer: a batch is not all-or-nothing, so the sender learns which note it
/// should not have offered instead of only that something was wrong.
async fn post_notes(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let token = bearer(&headers);
    let now = jiff::Timestamp::now().to_string();
    let mut hub = match state.hub() {
        Ok(h) => h,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("hub record unavailable: {e}") })),
            )
                .into_response();
        }
    };
    let licence = LicenceState::read(&hub, jiff::Timestamp::now());
    match super::ingest_notes(&mut hub, &licence, token.as_deref(), &body, &now) {
        Ok(a) => (StatusCode::OK, Json(json!(a))).into_response(),
        Err(refusal) => {
            let code = match &refusal {
                Refusal::NotAuthorised(_) => StatusCode::UNAUTHORIZED,
                Refusal::NotCollecting(_) => StatusCode::SERVICE_UNAVAILABLE,
                _ => StatusCode::BAD_REQUEST,
            };
            (code, Json(json!({ "error": refusal.to_string() }))).into_response()
        }
    }
}

async fn post_ingest(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let token = bearer(&headers);
    let version = client_version(&headers);
    let machine = client_machine(&headers);
    let now = jiff::Timestamp::now().to_string();

    let mut hub = match state.hub() {
        Ok(h) => h,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("hub record unavailable: {e}") })),
            )
                .into_response();
        }
    };

    // Read per request, not at startup: a licence that lapses while the service runs has to
    // take effect without somebody remembering to restart it.
    let licence = LicenceState::read(&hub, jiff::Timestamp::now());

    match ingest(
        &mut hub,
        &licence,
        token.as_deref(),
        &body,
        version.as_deref(),
        &now,
    ) {
        Ok(a) => {
            // Which machine this device is on, for the seat count. Best effort: a delivery
            // that was taken is not turned into a failure over a name.
            if let Some(m) = &machine {
                let _ = hub.set_machine(&a.device, m);
            }
            (StatusCode::OK, Json(json!(a))).into_response()
        }
        Err(refusal) => {
            // The status code carries the difference the sender has to act on: fix your
            // credentials, fix your file, or send what is missing first.
            let code = match &refusal {
                Refusal::NotAuthorised(_) => StatusCode::UNAUTHORIZED,
                Refusal::BadBundle(_) => StatusCode::BAD_REQUEST,
                Refusal::WrongAnchor { .. } => StatusCode::CONFLICT,
                // 503, not 402: the sender did nothing wrong and should try again later,
                // which is exactly what this code tells every retrying client on earth.
                Refusal::NotCollecting(_) => StatusCode::SERVICE_UNAVAILABLE,
            };
            let mut body = json!({ "error": refusal.to_string() });
            if let Refusal::WrongAnchor { expected, got } = &refusal {
                body["expected_anchor"] = json!(expected);
                body["got_anchor"] = json!(got);
            }
            (code, Json(body)).into_response()
        }
    }
}

/// Who is out there, when they were last heard from, and how far their chain has come.
///
/// No row content: this answers "is the fleet reporting", not "what did people do". The
/// second question has its own path, and in the design it needs two people to walk it.
async fn get_fleet(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    ConnectInfo(from): ConnectInfo<std::net::SocketAddr>,
) -> Response {
    // Device names and when each was last heard from are not row content, but they are still
    // a picture of an organisation, and this had no authentication at all.
    if !matches!(who(&state, &headers, &from), Who::Admin) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "sign in at / first" })),
        )
            .into_response();
    }
    let hub = match state.hub() {
        Ok(h) => h,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("hub record unavailable: {e}") })),
            )
                .into_response();
        }
    };
    match hub.devices() {
        Ok(devices) => (StatusCode::OK, Json(json!({ "devices": devices }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

// ---------------------------------------------------------------------------------------
// The two roles the two-person rule rests on. Before this they had a credential, a login
// box that accepted it, and nowhere to go: approving a request and countersigning a bereich
// were reachable only from a shell on the hub's own machine — the machine whose operator
// they are there to check.

/// The signing view, for a countersigner or an auditor. `None` for anybody else.
fn signer_of(
    state: &HubState,
    headers: &HeaderMap,
) -> Option<(String, String, super::access::Role)> {
    use super::access::Role;
    match signed_in(state, headers)? {
        super::admin::Who::Principal { id, name, role }
            if matches!(role, Role::Auditor | Role::Countersigner) =>
        {
            Some((id, name, role))
        }
        _ => None,
    }
}

async fn get_requests(State(state): State<Arc<HubState>>, headers: HeaderMap) -> Response {
    use super::access::Role;
    let Some((id, name, role)) = signer_of(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    let Ok(hub) = state.hub() else {
        return (StatusCode::INTERNAL_SERVER_ERROR, PLAINTEXT).into_response();
    };
    let now = jiff::Timestamp::now();
    let all = hub.requests().unwrap_or_default();
    // An auditor sees their own and nobody else's: the reasons other people wrote are not
    // their business, and a page that lists them would make the reason field unusable.
    let requests: Vec<_> = all
        .into_iter()
        .filter(|r| role == Role::Countersigner || r.requester == id)
        .map(|r| {
            let st = r.state(now);
            (r, st)
        })
        .collect();
    let grants = if role == Role::Countersigner {
        hub.devices()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|d| hub.grants_for_device(&d.id).ok())
            .flatten()
            .filter(|g| g.is_pending())
            .collect()
    } else {
        Vec::new()
    };
    let purges = if role == Role::Countersigner {
        hub.purges()
            .unwrap_or_default()
            .into_iter()
            .filter(|p| p.is_pending())
            .collect()
    } else {
        Vec::new()
    };
    let assignments = if role == Role::Countersigner {
        hub.pending_assignments().unwrap_or_default()
    } else {
        Vec::new()
    };
    let log = if role == Role::Countersigner {
        hub.hub_events(super::page::LOG_ON_PAGE).unwrap_or_default()
    } else {
        Vec::new()
    };
    let devices = hub
        .devices()
        .unwrap_or_default()
        .into_iter()
        .filter(|d| d.is_active())
        .map(|d| (d.id, d.name))
        .collect();
    let flash = state.take_flash(&headers);
    let view = super::page::SigningView {
        name: &name,
        id: &id,
        role,
        requests,
        grants,
        purges,
        assignments,
        names: hub.principal_names().unwrap_or_default(),
        log,
        devices,
        flash,
    };
    html(super::page::signing_page(&view))
}

/// The second signature on a purge, from the page. Carries it out, like the command does.
async fn countersign_purge(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    use super::access::Role;
    use super::store::PurgeOutcome as O;
    let Some((_, name, role)) = signer_of(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    if role != Role::Countersigner {
        return Redirect::to("/requests").into_response();
    }
    let now = jiff::Timestamp::now().to_string();
    {
        let Ok(hub) = state.hub() else {
            return (StatusCode::INTERNAL_SERVER_ERROR, PLAINTEXT).into_response();
        };
        let token =
            super::admin::cookie_from(headers.get(header::COOKIE).and_then(|v| v.to_str().ok()));
        let Some(who) = session_principal(&state, token.as_deref(), &hub) else {
            return Redirect::to("/login").into_response();
        };
        let message = match hub.countersign_purge(&id, &who, &now) {
            Ok(O::CarriedOut { rows, devices }) => Ok(format!(
                "{id} carried out, countersigned by {name}: {rows} row(s) removed from {} device(s).",
                devices.len()
            )),
            Ok(O::Unknown) => Err(format!("{id}: no purge with that id.")),
            Ok(O::AlreadyDone { by }) => Err(format!(
                "{id} was already carried out, countersigned by {by}."
            )),
            Ok(O::SamePerson) => Err(format!(
                "{id} was proposed by you. Two signatures from one hand are one signature."
            )),
            Err(e) => Err(e.to_string()),
        };
        state.set_flash(&headers, message);
    }
    Redirect::to("/requests").into_response()
}

#[derive(serde::Deserialize)]
struct EnrolBody {
    code: String,
    machine: String,
    project: String,
}

/// A machine asking for a device of its own, with the code from a fleet invitation.
///
/// No token: the code is the credential, and only its hash is on record. Every refusal is a
/// reason a person can act on, except an unknown code, which gets the same answer whether it
/// never existed or was withdrawn.
///
/// Every refusal is in the hub's log, and an address that keeps trying unknown codes is
/// slowed and then turned away before its code is looked at; `attempts.rs` says what is
/// counted and why.
async fn post_enrol(
    State(state): State<Arc<HubState>>,
    ConnectInfo(from): ConnectInfo<std::net::SocketAddr>,
    Json(body): Json<EnrolBody>,
) -> Response {
    use super::store::EnrolRefusal as R;
    let ticket = match state
        .enrol_attempts
        .admit(from.ip(), std::time::Instant::now())
    {
        Ok(t) => t,
        Err(wait) => {
            // Answered in words the launcher shows as they are, and without touching the
            // record: a locked address costs the hub nothing, which is the point of the lock.
            let minutes = wait.as_secs().div_ceil(60);
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, wait.as_secs().to_string())],
                Json(json!({
                    "error": format!(
                        "too many enrolments with an unknown code came from this address; \
                         try again in {minutes} minute(s), and check that the invitation file \
                         is the one you were sent"
                    ),
                    "refused": { "refused": "too-many-attempts", "detail": wait.as_secs() },
                })),
            )
                .into_response();
        }
    };
    // Everything that holds the record happens in here, and the delay for a guess after it:
    // a sleeping guesser must not keep the hub from everybody else.
    let (refusal, guess) = match enrol_and_record(&state, ticket, from, &body) {
        Ok(response) => return response,
        Err(refused) => refused,
    };
    if guess {
        stumble().await;
    }
    let status = match &refusal {
        R::UnknownCode => StatusCode::UNAUTHORIZED,
        R::Expired(_) | R::UsedUp(_) => StatusCode::FORBIDDEN,
        R::NotLicensed(_) => StatusCode::SERVICE_UNAVAILABLE,
        R::NoSeat(_) => StatusCode::CONFLICT,
        R::BadRequest(_) => StatusCode::BAD_REQUEST,
    };
    (
        status,
        Json(json!({ "error": refusal.to_string(), "refused": refusal })),
    )
        .into_response()
}

/// The part of an enrolment that holds the record: ask, settle the attempt, write the log.
/// `Ok` is a finished answer; `Err` is a refusal, and whether it was a guess.
fn enrol_and_record(
    state: &HubState,
    ticket: super::attempts::Ticket,
    from: std::net::SocketAddr,
    body: &EnrolBody,
) -> Result<Response, (super::store::EnrolRefusal, bool)> {
    use super::store::EnrolRefusal as R;
    let now = jiff::Timestamp::now();
    let Ok(hub) = state.hub() else {
        ticket.unasked(std::time::Instant::now());
        return Ok((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "hub record unavailable" })),
        )
            .into_response());
    };
    let licence = LicenceState::read(&hub, now);
    let outcome = hub.enrol_with_code(
        &body.code,
        &body.machine,
        &body.project,
        &licence,
        &now.to_string(),
    );
    let refusal = match outcome {
        Ok(Ok((device, token))) => {
            ticket.enrolled(std::time::Instant::now());
            return Ok((
                StatusCode::OK,
                Json(json!({
                    "device": device.id, "name": device.name, "machine": device.machine,
                    "token": token, "hub_cert_sha256": super::pin_to_offer(&hub),
                })),
            )
                .into_response());
        }
        Err(e) => {
            ticket.unasked(std::time::Instant::now());
            return Ok((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
                .into_response());
        }
        Ok(Err(refusal)) => refusal,
    };
    let guess = refusal == R::UnknownCode;
    if matches!(refusal, R::BadRequest(_)) {
        // Refused before any code was looked at: nothing was tried, nothing to count.
        ticket.unasked(std::time::Instant::now());
    } else {
        let settled = ticket.refused(guess, std::time::Instant::now());
        let address = from.ip().to_canonical().to_string();
        let stamp = now.to_string();
        // A refusal that could not be written is still a refusal; the service log says the
        // hub's own log is missing a line rather than the machine being let in or told 500.
        if settled.record
            && let Err(e) =
                hub.record_enrol_refusal(&refusal, &body.machine, &body.project, &address, &stamp)
        {
            super::service::log(&format!(
                "enrolment refusal from {address} not recorded: {e}"
            ));
        }
        if let Some(lock) = settled.locked {
            super::service::log(&format!(
                "enrolment: {address} tried {} unknown codes and is turned away for {} s",
                super::attempts::MAX_GUESSES,
                lock.as_secs()
            ));
            if let Err(e) = hub.record_enrol_lock(&address, lock.as_secs(), &stamp) {
                super::service::log(&format!("enrolment lock for {address} not recorded: {e}"));
            }
        }
    }
    Err((refusal, guess))
}

#[derive(serde::Deserialize)]
struct AskForm {
    device: String,
    reason: String,
}

async fn post_request(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Form(form): Form<AskForm>,
) -> Response {
    use super::access::Role;
    let Some((_, _, role)) = signer_of(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    if role != Role::Auditor {
        return Redirect::to("/requests").into_response();
    }
    let now = jiff::Timestamp::now().to_string();
    {
        let Ok(hub) = state.hub() else {
            return (StatusCode::INTERNAL_SERVER_ERROR, PLAINTEXT).into_response();
        };
        // Through `principal_for`, not through the session alone: it is the one place that
        // authenticates and checks the role in a single step, and `create_request` wants a
        // `Principal` rather than a name off a cookie.
        let token =
            super::admin::cookie_from(headers.get(header::COOKIE).and_then(|v| v.to_str().ok()));
        let who = match session_principal(&state, token.as_deref(), &hub) {
            Some(p) => p,
            None => return Redirect::to("/login").into_response(),
        };
        let reason = form.reason.trim();
        let outcome = if reason.is_empty() {
            Err(
                "a request needs a reason: it is the only thing the countersigner reads"
                    .to_string(),
            )
        } else {
            let device = (!form.device.trim().is_empty()).then(|| form.device.trim());
            hub.create_request(&who, device, None, None, reason, &now)
                .map(|r| {
                    format!(
                        "Asked. {} is waiting for somebody else to countersign it.",
                        r.id
                    )
                })
                .map_err(|e| e.to_string())
        };
        state.set_flash(&headers, outcome);
    }
    Redirect::to("/requests").into_response()
}

/// The `Principal` behind a live session, for the calls that need one.
fn session_principal(
    state: &HubState,
    token: Option<&str>,
    hub: &super::store::HubStore,
) -> Option<super::access::Principal> {
    let who = session_who_in(state, token?, hub)?;
    let super::admin::Who::Principal { id, .. } = who else {
        return None;
    };
    hub.principals().ok()?.into_iter().find(|p| p.id == id)
}

async fn approve(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    use super::access::Role;
    let Some((_, _, role)) = signer_of(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    if role != Role::Countersigner {
        return Redirect::to("/requests").into_response();
    }
    let now = jiff::Timestamp::now();
    {
        let Ok(hub) = state.hub() else {
            return (StatusCode::INTERNAL_SERVER_ERROR, PLAINTEXT).into_response();
        };
        let token =
            super::admin::cookie_from(headers.get(header::COOKIE).and_then(|v| v.to_str().ok()));
        let Some(who) = session_principal(&state, token.as_deref(), &hub) else {
            return Redirect::to("/login").into_response();
        };
        // Seven days, which is the window `hub approve` offers by default. It is a decision
        // with a clock on it: an approval without one is a permanent right nobody granted.
        // A `SignedDuration`, not `Span::days`: a timestamp has no calendar, and adding days
        // to it panicked on every approval through this page (S17, 2026-11-10).
        let until = (now + jiff::SignedDuration::from_hours(7 * 24)).to_string();
        let message = match hub.approve_request(&id, &who, &until, &now.to_string()) {
            Ok(r) => Ok(format!(
                "{} is open until {}.",
                r.id,
                r.expires_at.as_deref().unwrap_or(&until)
            )),
            Err(d) => Err(d.to_string()),
        };
        state.set_flash(&headers, message);
    }
    Redirect::to("/requests").into_response()
}

/// The second signature on an editor's bereich, from the page (S18). Countersigners only.
async fn countersign_assignment(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    axum::extract::Path((id, bereich)): axum::extract::Path<(String, String)>,
) -> Response {
    use super::access::Role;
    use super::store::CountersignOutcome as O;
    let Some((_, name, role)) = signer_of(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    if role != Role::Countersigner {
        return Redirect::to("/requests").into_response();
    }
    let now = jiff::Timestamp::now().to_string();
    {
        let Ok(hub) = state.hub() else {
            return (StatusCode::INTERNAL_SERVER_ERROR, PLAINTEXT).into_response();
        };
        let token =
            super::admin::cookie_from(headers.get(header::COOKIE).and_then(|v| v.to_str().ok()));
        let Some(who) = session_principal(&state, token.as_deref(), &hub) else {
            return Redirect::to("/login").into_response();
        };
        let person = hub
            .principal_names()
            .map(|n| n.of(&id).to_string())
            .unwrap_or_else(|_| id.clone());
        let message = match hub.countersign_assignment(&id, &bereich, &who, &now) {
            Ok(O::Signed) => Ok(format!(
                "{person} now sees conflicts in {bereich}, countersigned by {name}."
            )),
            Ok(O::Unknown | O::Withdrawn) => {
                Err(format!("{person} is not written down for {bereich}."))
            }
            Ok(O::AlreadySigned { by }) => Err(format!(
                "{person} in {bereich} was already countersigned by {by}."
            )),
            Ok(O::SamePerson) => Err(format!(
                "{person} in {bereich}: two signatures from one hand are one signature."
            )),
            Err(e) => Err(e.to_string()),
        };
        state.set_flash(&headers, message);
    }
    Redirect::to("/requests").into_response()
}

async fn countersign(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    use super::access::Role;
    use super::store::CountersignOutcome as O;
    let Some((_, name, role)) = signer_of(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    if role != Role::Countersigner {
        return Redirect::to("/requests").into_response();
    }
    let now = jiff::Timestamp::now().to_string();
    {
        let Ok(hub) = state.hub() else {
            return (StatusCode::INTERNAL_SERVER_ERROR, PLAINTEXT).into_response();
        };
        let token =
            super::admin::cookie_from(headers.get(header::COOKIE).and_then(|v| v.to_str().ok()));
        let Some(who) = session_principal(&state, token.as_deref(), &hub) else {
            return Redirect::to("/login").into_response();
        };
        // Each outcome is its own sentence, and only one of them is good news. The page
        // colours them apart, which is why they are not flattened into a string here.
        let message = match hub.countersign_grant(&id, &who, &now) {
            Ok(O::Signed) => Ok(format!("{id} takes effect now, countersigned by {name}.")),
            Ok(O::Unknown) => Err(format!("{id}: no grant with that id.")),
            Ok(O::Withdrawn) => Err(format!(
                "{id} was withdrawn. Reviving it is a new decision: it needs a new grant, \
                 with its reason."
            )),
            Ok(O::AlreadySigned { by }) => Err(format!("{id} was already countersigned by {by}.")),
            Ok(O::SamePerson) => Err(format!(
                "{id} was written by you. Two signatures from one hand are one signature."
            )),
            Err(e) => Err(e.to_string()),
        };
        state.set_flash(&headers, message);
    }
    Redirect::to("/requests").into_response()
}

#[cfg(test)]
mod invitation_tests {
    /// An invitation from the page pins the certificate the hub serves, as the command and
    /// the fleet invitations do. Without it a hub with its own certificate was unreachable
    /// from a machine invited through the page: the connection failed rather than trusting
    /// a certificate nobody had told it to expect.
    #[test]
    fn an_invitation_from_the_page_carries_the_pin() {
        let hub = super::HubStore::in_memory().unwrap();
        super::super::remember_pin(&hub, Some("AB:CD")).unwrap();
        let (device, token) = hub.add_device("laptop", "2026-10-25T00:00:00Z").unwrap();
        let inv = super::web_invitation(&hub, &device, &token, "https://hub.internal:7788");
        assert_eq!(inv["hub_cert_sha256"], "AB:CD");
        let parsed = super::super::client::parse_invitation(&inv.to_string()).unwrap();
        assert_eq!(parsed.hub_cert_sha256.as_deref(), Some("AB:CD"));
    }

    /// The invitation carries the device token in the clear. It used to be written with the
    /// default mode, which on most systems is readable by everybody on the hub.
    #[cfg(unix)]
    #[test]
    fn an_invitation_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = super::write_invitation(&dir.path().join("hub.db"), "dev_1", "{}").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{mode:o}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}\n");
    }
}
