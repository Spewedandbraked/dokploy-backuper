pub mod app;
pub mod ui;

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use crossterm::event::{self, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::Backend;
use ratatui::Terminal;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::config::Config;
use crate::model::Shared;
use crate::sync::{Engine, EngineEvent};
use app::App;

pub fn run(
    engine: Arc<Engine>,
    shared: Arc<Mutex<Shared>>,
    config_path: PathBuf,
    config: Config,
    rx: UnboundedReceiver<EngineEvent>,
) -> Result<()> {
    enable_raw_mode()?;
    let mut out = io::stdout();
    if let Err(e) = execute!(out, EnterAlternateScreen) {
        let _ = disable_raw_mode();
        return Err(e.into());
    }

    let backend = ratatui::backend::CrosstermBackend::new(out);
    let mut terminal = match Terminal::new(backend) {
        Ok(t) => t,
        Err(e) => {
            let _ = disable_raw_mode();
            let _ = execute!(io::stdout(), LeaveAlternateScreen);
            return Err(e.into());
        }
    };

    let app = App::new(
        engine,
        shared,
        config_path,
        config,
        tokio::runtime::Handle::current(),
    );
    let result = run_loop(&mut terminal, app, rx);

    let _ = disable_raw_mode();
    let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
    let _ = terminal.show_cursor();
    result
}

fn run_loop<B: Backend>(
    terminal: &mut Terminal<B>,
    mut app: App,
    mut rx: UnboundedReceiver<EngineEvent>,
) -> Result<()> {
    let mut dirty = true;
    let mut last_tick = std::time::Instant::now();

    loop {
        while rx.try_recv().is_ok() {
            dirty = true;
        }
        // Periodic redraw keeps "NEXT DUE" / relative state fresh.
        if last_tick.elapsed() >= Duration::from_secs(1) {
            last_tick = std::time::Instant::now();
            dirty = true;
        }

        if dirty {
            terminal.draw(|frame| app.draw(frame))?;
            dirty = false;
        }

        if app.should_quit {
            break;
        }

        if event::poll(Duration::from_millis(100))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    app.on_key(key);
                    dirty = true;
                }
                Event::Resize(_, _) => dirty = true,
                _ => {}
            }
        }
    }

    Ok(())
}
