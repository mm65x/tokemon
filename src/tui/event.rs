use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crossterm::event::{Event as CrosstermEvent, KeyEventKind, MouseButton, MouseEventKind};
use tokio::sync::mpsc;

/// Poll slice for the input reader thread so `stop()` returns promptly.
const INPUT_POLL_SLICE: Duration = Duration::from_millis(50);

/// Application-level events.
#[derive(Debug, Clone)]
pub enum Event {
    /// A key was pressed.
    Key(crossterm::event::KeyEvent),
    /// A mouse button was pressed, the wheel was scrolled, or the pointer moved.
    Mouse(crossterm::event::MouseEvent),
    /// Terminal was resized (values used by ratatui's `frame.area()` implicitly).
    #[allow(dead_code)]
    Resize(u16, u16),
    /// Tick — time to poll for data updates.
    Tick,
    /// The file watcher detected changes and updated the cache.
    DataChanged,
    /// A warning from the background watcher or data loading.
    /// Displayed briefly in the status bar instead of printing to stderr.
    Warning(String),
    /// Background or explicit update check finished.
    UpdateCheckFinished {
        result: Result<crate::update::UpdateCheckInfo, String>,
        explicit: bool,
    },
    /// Background poll of subscription quota (5-hour / weekly limits) finished.
    QuotaUpdated(crate::quota::QuotaReport),
}

/// Drives the event loop, forwarding crossterm events and emitting periodic
/// tick events through an `mpsc` channel.
pub struct EventHandler {
    rx: mpsc::UnboundedReceiver<Event>,
    tx: mpsc::UnboundedSender<Event>,
    tick_rate: Duration,
    stop_flag: Option<Arc<AtomicBool>>,
    input_thread: Option<JoinHandle<()>>,
    tick_task: Option<tokio::task::JoinHandle<()>>,
}

impl EventHandler {
    /// Create a new event handler.
    ///
    /// * `tick_rate` — how often to emit `Event::Tick` (data poll interval).
    #[must_use]
    pub fn new(tick_rate: Duration) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            rx,
            tx,
            tick_rate,
            stop_flag: None,
            input_thread: None,
            tick_task: None,
        }
    }

    /// Get a clone of the sender for external use (e.g. file watcher, update check).
    #[must_use]
    #[allow(dead_code)]
    pub fn sender(&self) -> mpsc::UnboundedSender<Event> {
        self.tx.clone()
    }

    /// Start the background event loop: a joinable input polling thread and a
    /// periodic tick task. Calling `start` while already running restarts cleanly.
    pub fn start(&mut self) {
        self.stop();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_input = Arc::clone(&stop);
        let tx_input = self.tx.clone();
        let input_thread = std::thread::spawn(move || {
            run_input_loop(&stop_input, &tx_input, poll_and_read_crossterm);
        });

        let tx_tick = self.tx.clone();
        let tick_rate = self.tick_rate.max(Duration::from_millis(50));
        let tick_task = tokio::spawn(async move {
            let mut tick_interval =
                tokio::time::interval_at(tokio::time::Instant::now() + tick_rate, tick_rate);
            tick_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick_interval.tick().await;
                if tx_tick.send(Event::Tick).is_err() {
                    break;
                }
            }
        });

        self.stop_flag = Some(stop);
        self.input_thread = Some(input_thread);
        self.tick_task = Some(tick_task);
    }

    /// Stop input reading and tick emission, joining the input thread cleanly
    /// so external subprocesses can take exclusive ownership of stdin.
    pub fn stop(&mut self) {
        if let Some(flag) = self.stop_flag.take() {
            flag.store(true, Ordering::Relaxed);
        }
        if let Some(task) = self.tick_task.take() {
            task.abort();
        }
        if let Some(thread) = self.input_thread.take() {
            let _ = thread.join();
        }
    }

    /// Receive the next event. Returns `None` if the channel is closed.
    pub async fn next(&mut self) -> Option<Event> {
        self.rx.recv().await
    }

    /// Try to receive the next event without blocking.
    #[allow(dead_code)]
    pub fn try_next(&mut self) -> Result<Event, mpsc::error::TryRecvError> {
        self.rx.try_recv()
    }
}

impl Drop for EventHandler {
    fn drop(&mut self) {
        self.stop();
    }
}

fn poll_and_read_crossterm(timeout: Duration) -> io::Result<Option<CrosstermEvent>> {
    if crossterm::event::poll(timeout)? {
        Ok(Some(crossterm::event::read()?))
    } else {
        Ok(None)
    }
}

fn run_input_loop<F>(stop: &AtomicBool, tx: &mpsc::UnboundedSender<Event>, mut poll_read: F)
where
    F: FnMut(Duration) -> io::Result<Option<CrosstermEvent>>,
{
    while !stop.load(Ordering::Relaxed) {
        match poll_read(INPUT_POLL_SLICE) {
            Ok(Some(evt)) => {
                if let Some(mapped) = map_crossterm_event(&evt) {
                    if tx.send(mapped).is_err() {
                        break;
                    }
                }
            }
            Ok(None) => {}
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

fn map_crossterm_event(event: &CrosstermEvent) -> Option<Event> {
    match event {
        CrosstermEvent::Key(key) if key.kind == KeyEventKind::Press => Some(Event::Key(*key)),
        CrosstermEvent::Mouse(mouse)
            if matches!(
                mouse.kind,
                MouseEventKind::Down(MouseButton::Left | MouseButton::Right)
                    | MouseEventKind::ScrollUp
                    | MouseEventKind::ScrollDown
                    | MouseEventKind::Moved
            ) =>
        {
            Some(Event::Mouse(*mouse))
        }
        CrosstermEvent::Resize(width, height) => Some(Event::Resize(*width, *height)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use crossterm::event::{
        KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind,
    };
    use tokio::sync::mpsc;

    use super::{map_crossterm_event, run_input_loop, CrosstermEvent, Event, EventHandler};

    #[test]
    fn routes_mouse_events() {
        let mouse = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 12,
            row: 4,
            modifiers: KeyModifiers::NONE,
        };

        let mapped = map_crossterm_event(&CrosstermEvent::Mouse(mouse));

        assert!(matches!(mapped, Some(Event::Mouse(event)) if event == mouse));

        let right = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: 8,
            row: 2,
            modifiers: KeyModifiers::NONE,
        };
        let mapped_right = map_crossterm_event(&CrosstermEvent::Mouse(right));
        assert!(matches!(mapped_right, Some(Event::Mouse(event)) if event == right));
    }

    #[test]
    fn ignores_key_release_events() {
        let key = KeyEvent {
            code: KeyCode::Char('q'),
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Release,
            state: KeyEventState::NONE,
        };

        assert!(map_crossterm_event(&CrosstermEvent::Key(key)).is_none());
    }

    #[test]
    fn routes_mouse_motion() {
        let mouse = MouseEvent {
            kind: MouseEventKind::Moved,
            column: 12,
            row: 4,
            modifiers: KeyModifiers::NONE,
        };

        assert!(matches!(
            map_crossterm_event(&CrosstermEvent::Mouse(mouse)),
            Some(Event::Mouse(event)) if event == mouse
        ));
    }

    #[test]
    fn input_loop_forwards_events_and_stops_cleanly() {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let stop_clone = Arc::clone(&stop);
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = Arc::clone(&calls);

        let handle = std::thread::spawn(move || {
            run_input_loop(&stop_clone, &tx, |_| {
                let n = calls_clone.fetch_add(1, Ordering::Relaxed);
                if n == 0 {
                    Ok(Some(CrosstermEvent::Key(KeyEvent::from(KeyCode::Char(
                        ':',
                    )))))
                } else {
                    std::thread::sleep(Duration::from_millis(5));
                    Ok(None)
                }
            });
        });

        let received = rx.blocking_recv().expect("receive mapped ':' key");
        assert!(matches!(
            received,
            Event::Key(k) if k.code == KeyCode::Char(':')
        ));
        let started = Instant::now();
        stop.store(true, Ordering::Relaxed);
        handle.join().expect("input thread joins cleanly");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn event_handler_start_and_stop_exit_cleanly_in_runtime() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut handler = EventHandler::new(Duration::from_millis(60));
            handler.start();
            tokio::time::sleep(Duration::from_millis(20)).await;
            handler.stop();
            handler.start();
            handler.stop();
        });
    }
}
