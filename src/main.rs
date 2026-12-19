use adw::prelude::*;
use gtk::{gio, glib};
use std::ffi::OsStr;
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

/// The result of one update run.
enum Outcome {
    Staged,
    UpToDate,
    Failed(String),
}

fn main() -> glib::ExitCode {
    let app = adw::Application::builder()
        .application_id("io.github.birdietx.bluebird-updater")
        .build();
    app.connect_activate(build_ui);
    app.run()
}

fn build_ui(app: &adw::Application) {
    // Status page: large icon, title and description.
    let status = adw::StatusPage::builder()
        .icon_name("system-software-update-symbolic")
        .title("System updates")
        .description("Click the button to check for updates.")
        .vexpand(true)
        .build();

    let progress = gtk::ProgressBar::builder()
        .show_text(true)
        .width_request(300)
        .halign(gtk::Align::Center)
        .visible(false)
        .build();

    let button = gtk::Button::builder()
        .label("Check for updates")
        .halign(gtk::Align::Center)
        .build();
    button.add_css_class("pill");

    let restart_button = gtk::Button::builder()
        .label("Restart now")
        .halign(gtk::Align::Center)
        .visible(false)
        .build();
    restart_button.add_css_class("suggested-action");
    restart_button.add_css_class("pill");

    restart_button.connect_clicked(|_| {
        let args = [OsStr::new("gnome-session-quit"), OsStr::new("--reboot")];
        if let Err(e) = gio::Subprocess::newv(&args, gio::SubprocessFlags::NONE) {
            eprintln!("Could not start gnome-session-quit: {e}");
        }
    });

    let buttons = gtk::Box::new(gtk::Orientation::Vertical, 12);
    buttons.append(&progress);
    buttons.append(&button);
    buttons.append(&restart_button);
    status.set_child(Some(&buttons));

    // Command output, in a section that is closed by default.
    let output = gtk::TextView::builder()
        .editable(false)
        .monospace(true)
        .build();
    let scroll = gtk::ScrolledWindow::builder()
        .child(&output)
        .min_content_height(200)
        .build();
    let details = gtk::Expander::builder()
        .label("Details")
        .child(&scroll)
        .margin_start(12)
        .margin_end(12)
        .margin_bottom(12)
        .build();

    button.connect_clicked(glib::clone!(
        #[weak] status,
        #[weak] progress,
        #[weak] output,
        #[weak] restart_button,
        move |button| {
            button.set_sensitive(false);
            restart_button.set_visible(false);
            progress.set_visible(true);
            status.set_icon_name(Some("system-software-update-symbolic"));
            status.set_title("Checking for updates…");
            status.set_description(Some(
                "This may take a while, you can continue using your computer.",
            ));

            glib::spawn_future_local(glib::clone!(
                #[weak] button,
                #[weak] status,
                #[weak] progress,
                #[weak] output,
                #[weak] restart_button,
                async move {
                    let outcome = update_system(&output, &progress).await;
                    show_outcome(&status, &outcome);
                    restart_button.set_visible(matches!(outcome, Outcome::Staged));
                    progress.set_visible(false);
                    button.set_sensitive(true);
                }
            ));
        }
    ));

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&adw::HeaderBar::new());
    content.append(&status);
    content.append(&details);

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Fedora Silverblue Updates")
        .default_width(600)
        .default_height(500)
        .content(&content)
        .build();
    window.present();
}

/// Changes the status page to show the result.
fn show_outcome(status: &adw::StatusPage, outcome: &Outcome) {
    match outcome {
        Outcome::Staged => {
            status.set_icon_name(Some("software-update-available-symbolic"));
            status.set_title("Update ready");
            status.set_description(Some("Restart the computer to install the update."));
        }
        Outcome::UpToDate => {
            status.set_icon_name(Some("emblem-ok-symbolic"));
            status.set_title("Your system is up to date");
            status.set_description(Some("No updates are available."));
        }
        Outcome::Failed(message) => {
            status.set_icon_name(Some("dialog-warning-symbolic"));
            status.set_title("The update failed");
            status.set_description(Some(message.as_str()));
        }
    }
}

/// Does the same steps as bluebird-update.sh.
async fn update_system(output: &gtk::TextView, progress: &gtk::ProgressBar) -> Outcome {
    output.buffer().set_text("");
    append(output, "Checking for updates from bluebird...\n\n");

    progress.set_fraction(0.0);
    progress.set_text(Some("Checking for updates…"));

    // The bar pulses while there is no layer count (checking and installing).
    let pulsing = Rc::new(Cell::new(true));
    let pulse_timer = glib::timeout_add_local(
        Duration::from_millis(150),
        glib::clone!(
            #[weak] progress,
            #[strong] pulsing,
            #[upgrade_or]
            glib::ControlFlow::Break,
            move || {
                if pulsing.get() {
                    progress.pulse();
                }
                glib::ControlFlow::Continue
            }
        ),
    );

    let ok = run_command(output, &["rpm-ostree", "upgrade"], |line| {
        let (done, total) = if let Some(step) = fetch_step(line) {
            step
        } else if let Some(count) = layers_needed(line) {
            (0, count)
        } else {
            return; // This line does not change the progress.
        };

        if total == 0 {
            return;
        }
        if done < total {
            pulsing.set(false);
            progress.set_fraction(done as f64 / total as f64 * 0.9);
            progress.set_text(Some(&format!(
                "Downloading layer {} of {}",
                done + 1,
                total
            )));
        } else {
            pulsing.set(true);
            progress.set_text(Some("Installing the update…"));
        }
    })
        .await;

    pulse_timer.remove();

    if !ok {
        return Outcome::Failed("Open Details for more information.".to_string());
    }

    match has_staged_update().await {
        Ok(true) => Outcome::Staged,
        Ok(false) => Outcome::UpToDate,
        Err(e) => Outcome::Failed(format!("Could not read the update status: {e}")),
    }
}

/// Reads the number from lines such as "ostree chunk layers needed: 12 (1.1 GB)".
fn layers_needed(line: &str) -> Option<u32> {
    let (_, rest) = line.split_once("layers needed:")?;
    rest.split_whitespace().next()?.parse().ok()
}

/// Reads lines such as "[X/Y] Fetching layer 0000000… (000 bytes)...done".
/// Gives (X, Y): the number of complete layers and the total.
fn fetch_step(line: &str) -> Option<(u32, u32)> {
    let rest = line.strip_prefix('[')?;
    let (numbers, text) = rest.split_once(']')?;
    if !text.trim_start().starts_with("Fetching") {
        return None;
    }
    let (done, total) = numbers.split_once('/')?;
    Some((done.trim().parse().ok()?, total.trim().parse().ok()?))
}

/// Runs a command and shows its output live.
/// Returns true if the command was successful.
async fn run_command(
    output: &gtk::TextView,
    args: &[&str],
    mut on_line: impl FnMut(&str),
) -> bool {
    let argv: Vec<&OsStr> = args.iter().map(|a| OsStr::new(*a)).collect();
    let flags = gio::SubprocessFlags::STDOUT_PIPE
        | gio::SubprocessFlags::STDERR_MERGE;

    let process = match gio::Subprocess::newv(&argv, flags) {
        Ok(p) => p,
        Err(e) => {
            append(output, &format!("Could not start the command: {e}\n"));
            return false;
        }
    };

    let stdout = process.stdout_pipe().expect("stdout is piped");
    let reader = gio::DataInputStream::new(&stdout);
    loop {
        match reader.read_line_utf8_future(glib::Priority::DEFAULT).await {
            Ok(Some(line)) => {
                append(output, &format!("{line}\n"));
                on_line(&line);
            }
            Ok(None) => break,
            Err(e) => {
                append(output, &format!("Read error: {e}\n"));
                break;
            }
        }
    }

    match process.wait_future().await {
        Ok(()) if process.is_successful() => true,
        Ok(()) => {
            append(
                output,
                &format!("\nThe command failed (exit code {}).\n", process.exit_status()),
            );
            false
        }
        Err(e) => {
            append(output, &format!("\nError: {e}\n"));
            false
        }
    }
}

/// Replaces: rpm-ostree status --json | jq -e '.deployments[] | select(.staged == true)'
async fn has_staged_update() -> Result<bool, String> {
    let args = [OsStr::new("rpm-ostree"), OsStr::new("status"), OsStr::new("--json")];
    let process = gio::Subprocess::newv(&args, gio::SubprocessFlags::STDOUT_PIPE)
        .map_err(|e| e.to_string())?;

    let (stdout, _) = process
        .communicate_utf8_future(None)
        .await
        .map_err(|e| e.to_string())?;
    let stdout = stdout.ok_or("rpm-ostree status gave no output")?;

    let status: serde_json::Value =
        serde_json::from_str(&stdout).map_err(|e| e.to_string())?;

    let staged = status["deployments"]
        .as_array()
        .map(|list| list.iter().any(|d| d["staged"] == true))
        .unwrap_or(false);
    Ok(staged)
}

fn append(output: &gtk::TextView, text: &str) {
    let buffer = output.buffer();
    let mark = buffer
        .mark("end")
        .unwrap_or_else(|| buffer.create_mark(Some("end"), &buffer.end_iter(), false));
    buffer.insert(&mut buffer.end_iter(), text);
    output.scroll_to_mark(&mark, 0.0, false, 0.0, 1.0);
}
