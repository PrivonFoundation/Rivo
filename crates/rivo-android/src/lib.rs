//! Native Android client for Rivo's LAN bridge. The agent and its tools stay on the
//! desktop; this app pairs once and then browses sessions and sends messages over HTTP.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rune::tok::{self, type_};
use rune::{App, AppSpec, Cx, El, TextEdit, Tx, Waker, col, row, text, text_input};
use serde_json::{Value, json};

#[derive(Clone)]
struct ChatLine {
    role: String,
    text: String,
    tool: Option<String>,
}

#[derive(Clone)]
struct SessionChip {
    id: String,
    title: String,
    busy: bool,
}

enum Request {
    Pair(String),
    Send(String),
}

#[derive(Default)]
struct Shared {
    host: String,
    token: String,
    active: String,
    pending: Option<Request>,
    sessions: Option<Value>,
    session: Option<Value>,
    error: String,
}

struct Phone {
    host: TextEdit,
    code: TextEdit,
    composer: TextEdit,
    shared: Arc<Mutex<Shared>>,
    paired: bool,
    error: String,
    title: String,
    sessions: Vec<SessionChip>,
    lines: Vec<ChatLine>,
}

impl Default for Phone {
    fn default() -> Self {
        Self {
            host: TextEdit::new("192.168.1.10:8787"),
            code: TextEdit::new(""),
            composer: TextEdit::new(""),
            shared: Arc::new(Mutex::new(Shared::default())),
            paired: false,
            error: String::new(),
            title: "Sessions".into(),
            sessions: Vec::new(),
            lines: Vec::new(),
        }
    }
}

impl Phone {
    fn request(&mut self, request: Request) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.host = self.host.text.clone();
            shared.pending = Some(request);
        }
    }

    fn select(&mut self, id: String) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.active = id;
        }
        self.title = "Loading…".into();
        self.lines.clear();
    }
}

fn api(host: &str, token: &str, post: bool, path: &str, body: Option<Value>) -> Result<Value, String> {
    let url = format!("http://{host}{path}");
    let request = if post { ureq::post(&url) } else { ureq::get(&url) };
    let request = request.set("Authorization", &format!("Bearer {token}"));
    let response = match body {
        Some(value) => request.set("Content-Type", "application/json").send_json(value),
        None => request.call(),
    };
    response.map_err(|e| e.to_string())?.into_json::<Value>().map_err(|e| e.to_string())
}

/// Blocking HTTP lives on this worker thread; the frame loop only reads the result.
fn worker(shared: Arc<Mutex<Shared>>, waker: Waker) {
    loop {
        thread::sleep(Duration::from_millis(1200));
        let (host, token, active, pending) = match shared.lock() {
            Ok(mut guard) => (guard.host.clone(), guard.token.clone(), guard.active.clone(), guard.pending.take()),
            Err(_) => continue,
        };
        if host.is_empty() {
            continue;
        }
        let mut error = String::new();
        let mut paired_token = None;
        match pending {
            Some(Request::Pair(code)) => {
                let body = json!({ "code": code, "name": "Rivo phone" });
                match api(&host, "", true, "/api/pair", Some(body)) {
                    Ok(value) => paired_token = value.get("token").and_then(Value::as_str).map(str::to_owned),
                    Err(e) => error = e,
                }
            }
            Some(Request::Send(text)) if !active.is_empty() => {
                let path = format!("/api/sessions/{active}/message");
                if let Err(e) = api(&host, &token, true, &path, Some(json!({ "text": text }))) {
                    error = e;
                }
            }
            _ => {}
        }
        let bearer = paired_token.clone().unwrap_or_else(|| token.clone());
        let mut sessions = None;
        let mut session = None;
        if !bearer.is_empty() && error.is_empty() {
            match api(&host, &bearer, false, "/api/sessions", None) {
                Ok(value) => sessions = Some(value),
                Err(e) => error = e,
            }
            if !active.is_empty() {
                let path = format!("/api/sessions/{active}");
                match api(&host, &bearer, false, &path, None) {
                    Ok(value) => session = Some(value),
                    Err(e) => error = e,
                }
            }
        }
        if let Ok(mut guard) = shared.lock() {
            if let Some(value) = paired_token {
                guard.token = value;
            }
            if let Some(value) = sessions {
                guard.sessions = Some(value);
            }
            if let Some(value) = session {
                guard.session = Some(value);
            }
            guard.error = error;
        }
        waker();
    }
}

fn poll(s: &mut Phone, _now: f64, _tx: &mut Tx) -> bool {
    let mut guard = match s.shared.lock() {
        Ok(guard) => guard,
        Err(_) => return false,
    };
    let mut changed = false;
    guard.host = s.host.text.clone();
    if guard.error != s.error {
        s.error = guard.error.clone();
        changed = true;
    }
    if (guard.token.is_empty()) == s.paired {
        s.paired = !guard.token.is_empty();
        changed = true;
    }
    if let Some(value) = guard.sessions.take() {
        let mut chips = Vec::new();
        if let Some(items) = value.as_array() {
            for item in items {
                chips.push(SessionChip {
                    id: item.get("id").and_then(Value::as_str).unwrap_or("").to_owned(),
                    title: item.get("title").and_then(Value::as_str).unwrap_or("Session").to_owned(),
                    busy: item.get("busy").and_then(Value::as_bool).unwrap_or(false),
                });
            }
        }
        s.sessions = chips;
        changed = true;
    }
    if let Some(value) = guard.session.take() {
        s.title = value.get("title").and_then(Value::as_str).unwrap_or("Session").to_owned();
        s.lines.clear();
        if let Some(items) = value.get("messages").and_then(Value::as_array) {
            for item in items {
                s.lines.push(ChatLine {
                    role: item.get("role").and_then(Value::as_str).unwrap_or("assistant").to_owned(),
                    text: item.get("text").and_then(Value::as_str).unwrap_or("").to_owned(),
                    tool: item.get("tools").and_then(Value::as_array)
                        .and_then(|tools| tools.first())
                        .and_then(|tool| tool.get("name").and_then(Value::as_str))
                        .map(str::to_owned),
                });
            }
        }
        changed = true;
    }
    changed
}

fn button(label: &'static str, press: fn(&mut Phone), theme: &tok::Theme) -> El {
    row().min_h(38.0).padding(10.0).radius(10.0).center_y()
        .fill(theme.card).on_press(press)
        .child(text(label).font(type_::LABEL).color(theme.text))
}

fn pair(s: &mut Phone) {
    let code = s.code.text.clone();
    s.request(Request::Pair(code));
}

fn send(s: &mut Phone) {
    let message = s.composer.text.clone();
    if !message.trim().is_empty() {
        s.composer.replace_text("");
        s.request(Request::Send(message));
    }
}

fn view(s: &Phone, cx: &mut Cx<Phone>) -> El {
    let t = tok::theme(cx.system_dark());
    let [top, right, bottom, left] = cx.safe_area();
    let pad = 12.0;
    let mut body = col().w_full().h_full().gap(10.0)
        .pt(pad + top).pr(pad + right)
        .pb(pad + bottom.max(cx.keyboard_inset())).pl(pad + left)
        .fill(t.bg);

    if !s.paired {
        return body
            .child(text("Rivo phone").font(type_::TITLE).color(t.text))
            .child(text("Enter the code from Rivo / Settings / Remote devices.")
                .font(type_::LABEL).color(t.text_secondary).wrap())
            .child(text_input(&s.host, type_::BODY).key("host").label("Desktop address")
                .placeholder("192.168.1.10:8787", t.text_secondary).color(t.text).on_edit(|s: &mut Phone| &mut s.host))
            .child(text_input(&s.code, type_::BODY).key("code").label("Pairing code")
                .placeholder("6-digit code", t.text_secondary).color(t.text).on_edit(|s: &mut Phone| &mut s.code))
            .child(button("Pair", pair, &t))
            .child(text(s.error.clone()).font(type_::LABEL).color(t.text_secondary).wrap());
    }

    body = body.child(text(s.title.clone()).font(type_::TITLE).color(t.text));
    let mut chips = row().w_full().gap(6.0);
    for session in &s.sessions {
        let id = session.id.clone();
        let title = session.title.clone();
        let busy = if session.busy { " …" } else { "" };
        chips = chips.child(
            row().padding(7.0).radius(8.0).fill(t.card)
                .on_press(move |s: &mut Phone| s.select(id.clone()))
                .child(text(format!("{title}{busy}")).font(type_::LABEL).color(t.text)),
        );
    }
    body = body.child(chips);

    let mut feed = col().w_full().gap(6.0).max_h(420.0)
        .scroll(rune::ScrollSpec { stick_bottom: true });
    for line in &s.lines {
        let who = if line.role == "user" { "You" } else { "Rivo" };
        let detail = match &line.tool {
            Some(name) => format!("{who}: {}\n[{}]", line.text, name),
            None => format!("{who}: {}", line.text),
        };
        feed = feed.child(row().w_full().padding(8.0).radius(8.0).fill(t.card)
            .child(text(detail).font(type_::BODY).color(t.text).wrap().w_full()));
    }
    body = body.child(feed)
        .child(text_input(&s.composer, type_::BODY).key("composer").label("Message")
            .placeholder("Message Rivo…", t.text_secondary).color(t.text).on_edit(|s: &mut Phone| &mut s.composer))
        .child(button("Send", send, &t))
        .child(text(s.error.clone()).font(type_::LABEL).color(t.text_secondary).wrap());
    body
}

pub fn start() {
    let spec = AppSpec::new("Rivo", (360.0, 800.0), Phone::default, view);
    let spec = AppSpec {
        poll: Some(poll),
        setup: Some(|s: &mut Phone, waker: Waker| {
            let shared = s.shared.clone();
            thread::spawn(move || worker(shared, waker));
        }),
        ..spec
    };
    App::new(spec).run();
}

rune::android_main!(start);

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn pair_screen_renders_without_panicking() {
        let mut rt = Runtime::new(Phone::default(), view, (360.0, 800.0), Env::new(true, 3.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
    }

    #[test]
    fn session_screen_renders_without_panicking() {
        let mut phone = Phone::default();
        {
            let mut shared = phone.shared.lock().unwrap();
            shared.token = "token".into();
            shared.active = "s1".into();
        }
        phone.paired = true;
        phone.title = "Demo session".into();
        phone.sessions.push(SessionChip { id: "s1".into(), title: "Demo session".into(), busy: false });
        phone.lines.push(ChatLine { role: "user".into(), text: "Hello".into(), tool: None });
        phone.lines.push(ChatLine {
            role: "assistant".into(),
            text: "Working on it".into(),
            tool: Some("write_file".into()),
        });
        let mut rt = Runtime::new(phone, view, (360.0, 800.0), Env::new(true, 3.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
    }
}
