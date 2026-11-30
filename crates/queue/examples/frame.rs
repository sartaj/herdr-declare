//! Render queue frames to a test backend and print them (dev check, no TTY needed).
//! `cargo run -p hd-queue --example frame` uses HERDR_DECLARE_QUEUE, else ORCH_LOG's queue-stub.jsonl.
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use hd_queue::{App, Filter, QueueClient, StubQueue};
use ratatui::{backend::TestBackend, Terminal};

fn dump(t: &Terminal<TestBackend>, label: &str) {
    println!("--- {label}");
    let b = t.backend().buffer();
    for y in 0..b.area.height {
        let line: String = (0..b.area.width).map(|x| b[(x, y)].symbol().to_string()).collect();
        println!("{}", line.trim_end());
    }
}

fn main() -> anyhow::Result<()> {
    let q = std::env::var("HERDR_DECLARE_QUEUE").map(StubQueue::at).unwrap_or_default();
    let mut app = App::new(Vec::new());
    app.reload(q.list(&Filter::default())?);
    let mut t = Terminal::new(TestBackend::new(100, 20))?;
    let k = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
    t.draw(|f| app.render(f))?;
    dump(&t, "initial");
    app.handle_key(k('j'), &q)?;
    app.handle_key(k(' '), &q)?;
    app.handle_key(k(' '), &q)?;
    app.handle_key(k('?'), &q)?;
    t.draw(|f| app.render(f))?;
    dump(&t, "after j, space, space, ?");
    Ok(())
}
