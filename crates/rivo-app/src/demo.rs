//! Seed conversations used by the headless scenes and by a fresh app's "example" session.

use std::path::PathBuf;

use rivo_agent::{Message, Role, Session, ToolCall};

pub fn demo_session() -> Session {
    let mut s = Session::new(
        "demo",
        "Port the sidebar to Rune",
        "rivo",
        PathBuf::from("."),
    );
    s.messages.clear();

    s.push(Message::new(
        Role::User,
        "Add a short overview to the README and document the architecture.",
    ));

    let mut b = Message::new(
        Role::Assistant,
        "Writing the section now. The write is confined to the workspace root, so the tool cannot touch files outside it.",
    );
    b.tools.push(done_with_diff(
        "call-2",
        "write_file",
        r##"{"path":"docs/overview.md","content":"# Rivo\n\nA native coding agent built with Rune."}"##,
        "wrote 78 bytes to docs/overview.md",
        "--- a/docs/overview.md\n+++ b/docs/overview.md\n@@ -1,0 +1,3 @@\n+# Rivo\n+\n+A native coding agent built with Rune.\n",
    ));
    b.tools.push(done_with_diff(
        "call-4",
        "edit_file",
        r##"{"path":"README.md","old_string":"Rivo is a native coding agent.","new_string":"Rivo is a native coding agent built with Rune.\nIt runs every tool call inside the workspace root."}"##,
        "edited README.md",
        "--- a/README.md\n+++ b/README.md\n@@ -4,3 +4,4 @@\n ## Architecture\n \n-Rivo is a native coding agent.\n+Rivo is a native coding agent built with Rune.\n+It runs every tool call inside the workspace root.\n",
    ));
    s.push(b);

    s.push(Message::new(
        Role::Assistant,
        "Added `docs/overview.md` and updated the README. The architecture section now explains the channel boundary between the engine and the UI.",
    ));
    s
}

pub fn streaming_session() -> Session {
    let mut s = demo_session();
    s.title = "Streaming a tool result".into();
    s.busy = true;
    s.push(Message::new(Role::User, "Search for every `on_submit` handler."));

    let mut a = Message::new(Role::Assistant, "Searching the workspace for that symbol…");
    let mut call = ToolCall::new("call-3".into(), "search".into(), r#"{"query":"on_submit"}"#.into());
    call.finished = false;
    call.result = Some("crates/rivo-app/src/main.rs:214: .on_submit(|s: &mut Rivo, _| s.submit())\ncrates/rivo-app/src/views.rs:88: // composer\n".into());
    a.tools.push(call);
    s.push(a);
    s
}

fn done(id: &str, name: &str, args: &str, result: &str) -> ToolCall {
    let mut c = ToolCall::new(id.into(), name.into(), args.into());
    c.finished = true;
    c.result = Some(result.into());
    c.ok = true;
    c
}

fn done_with_diff(id: &str, name: &str, args: &str, result: &str, diff: &str) -> ToolCall {
    let mut c = done(id, name, args, result);
    c.diff = Some(diff.into());
    c
}
