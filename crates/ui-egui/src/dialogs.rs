//! File dialogs, prompts, confirmation, recovery, exit and the update outcome.
//!
//! The dialogs live on the app's `DialogHost` (`app.dialogs`); what an answer goes on to run is held
//! in [`Pending`]. [`show`] runs once per root pass: the update flow, the dialogs, then the answers
//! they gave, the file pick to send and the pick answered. Each result is taken once from the host and
//! each pick answer once from the file service, so a second pass in the same frame applies nothing again.

use std::path::PathBuf;
use std::time::Duration;

use craft::host::{PickRequest, Picked};
use craft::ui::contract::{Bind, Props as _, Show as _};
use craft::ui::dialog::{
    CloseAnswer, CloseScope, DialogId, DialogResult, DialogStack, HostedUnsavedChangesDialog, PromptChoice, RecoveredDocument, RecoveryAnswer, RecoveryDialog,
    StackDialog, StandardPrompt, UnsavedChangesDialog, dialog_id,
};
use craft::ui::patterns::form_dialogs::{AboutColumn, AboutInfo, AboutLayout, AboutLink, AboutPages, Credits, FormDialog, HostedAbout};
use craft::ui::runtime::env::Env;
use craft::ui::runtime::open::{OpenRequest, request_open};
use craft::ui::runtime::windows::{WindowAction, WindowHost};
use craft::ui::sections::{DialogRole, FooterButton};
use craft::ui::shell::embed::CloseDecision;
use craft::ui::text::TextField;
use egui::{Context, Ui};
use loopcraft_engine::{CHANNEL_STATE_EXTENSION, MIXER_STATE_EXTENSION, PROJECT_EXTENSION, shown_links};
use serde_json::{Value, json};

use crate::{LoopcraftApp, export};

#[cfg(any(target_arch = "wasm32", test))]
type BrowserSaveReply = std::sync::mpsc::Receiver<Result<bool, String>>;
#[cfg(any(target_arch = "wasm32", test))]
type PendingBrowserSave = (loopcraft_engine::browser_document::PendingSave, BrowserSaveReply);
#[cfg(target_arch = "wasm32")]
type PendingBrowserOpen = (loopcraft_engine::browser_document::PendingOpen, std::sync::mpsc::Receiver<crate::BrowserSelection>);

/// The file dialogs the app opens, one per kind of file it reads or writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileDialog {
    /// A project to open.
    Open,
    /// The project's file to save to.
    Save,
    /// A WAV file to render to.
    ExportWav,
    /// An audio file or a SoundFont to bring in.
    ImportAudio,
    /// A MIDI file to import.
    ImportMidi,
    /// A SoundFont for an open MIDI import.
    OpenSoundFont,
    /// A MIDI file to write.
    ExportMidi,
    /// A folder to write several files into.
    ExportFolder,
    /// A FLAC file to render to.
    ExportFlac,
    /// An MP3 file to render to.
    ExportMp3,
    /// An Ogg Vorbis file to render to.
    ExportOgg,
    /// A folder to look for installed plugins in.
    PluginFolder,
    /// A zipped loop package to write.
    ExportZip,
    /// A zipped loop package to open.
    OpenZip,
    /// A mixer track state (`.loopmix`) to write, and one to read.
    SaveMixerState,
    /// A mixer track state to read.
    OpenMixerState,
    /// A channel state (`.loopchan`) to write, and one to read.
    SaveChannelState,
    /// A channel state to read.
    OpenChannelState,
}

impl FileDialog {
    /// The dialog for the state file `command` reads or writes, when a menu runs it: a
    /// programmatic call names its path.
    pub(crate) fn of_state(command: &str) -> Option<FileDialog> {
        Some(match command {
            "mixer.saveState" => FileDialog::SaveMixerState,
            "mixer.loadState" => FileDialog::OpenMixerState,
            "channel.saveState" => FileDialog::SaveChannelState,
            "channel.loadState" => FileDialog::OpenChannelState,
            _ => return None,
        })
    }

    /// The host pick request for this dialog: its filters and file names. Project files share the
    /// `document` folder memory and renders the `export` one; every other kind remembers its own.
    pub(crate) fn request(self) -> PickRequest {
        let save = |purpose: &str, kind: &str, extension: &str, name: String| PickRequest::save(purpose).filter(kind, &[extension]).file_name(name);
        let open = |purpose: &str, kind: &str, extensions: &[&str]| PickRequest::open(purpose).filter(kind, extensions);
        match self {
            FileDialog::Open => open("document", "Aha Downbeat project or package", &[PROJECT_EXTENSION, "zip"]),
            FileDialog::Save => save("document", "Aha Downbeat project", PROJECT_EXTENSION, format!("untitled.{PROJECT_EXTENSION}")),
            FileDialog::ExportWav => save("export", "WAV audio", "wav", "song.wav".into()),
            FileDialog::ImportAudio => open("audio", "Audio", loopcraft_audiofile::EXTENSIONS).filter("SoundFont", &["sf2"]),
            FileDialog::OpenSoundFont => open("soundfont", "SoundFont", &["sf2"]),
            FileDialog::ImportMidi => open("midi", "MIDI file", &["mid", "midi"]),
            FileDialog::ExportMidi => save("export", "MIDI file", "mid", "song.mid".into()),
            FileDialog::ExportFolder => PickRequest::folder("export"),
            FileDialog::ExportFlac => save("export", "FLAC audio", "flac", "song.flac".into()),
            FileDialog::ExportMp3 => save("export", "MP3 audio", "mp3", "song.mp3".into()),
            FileDialog::ExportOgg => save("export", "Ogg Vorbis audio", "ogg", "song.ogg".into()),
            FileDialog::PluginFolder => PickRequest::folder("plugins"),
            FileDialog::ExportZip => save("export", "Zipped loop package", "zip", "song.zip".into()),
            FileDialog::OpenZip => open("package", "Zipped loop package", &["zip"]),
            FileDialog::SaveMixerState => save("mixerState", "Mixer track state", MIXER_STATE_EXTENSION, format!("track.{MIXER_STATE_EXTENSION}")),
            FileDialog::OpenMixerState => open("mixerState", "Mixer track state", &[MIXER_STATE_EXTENSION]),
            FileDialog::SaveChannelState => save("channelState", "Channel state", CHANNEL_STATE_EXTENSION, format!("channel.{CHANNEL_STATE_EXTENSION}")),
            FileDialog::OpenChannelState => open("channelState", "Channel state", &[CHANNEL_STATE_EXTENSION]),
        }
    }
}

/// What an answered pick runs: a command with the path in its parameters, the same for a folder, or
/// the export that waits for its path.
pub(crate) enum Then {
    /// Sets `params["path"]` and runs the command again through `invoke_with`, so the dirty guard
    /// and the commands that ask more (`file.importMidi`) run as for a path given at once. The
    /// `bool` is `confirmed`: the guard (jobs, unsaved work) was passed before the pick, so the
    /// run is not asked twice.
    Run(&'static str, Value, bool),
    /// Sets the named field of the parameters (a command that names its file otherwise than
    /// `path`: `mixer.effect`'s `sample`) to the picked file and runs the command.
    Set(&'static str, Value, &'static str),
    /// Sets `params["path"]` to the folder and runs the command.
    Folder(&'static str, Value),
    /// Finishes an export with the picked path.
    Export(export::Pending),
    /// The MIDI import options in effect when the chooser opened.
    SoundFont(Value),
}

/// What the open dialogs go on to run, and the chosen exit. The dialogs themselves are on
/// `app.dialogs`; one of each kind is open at a time, so each holds one continuation.
#[derive(Default)]
pub(crate) struct Pending {
    /// The command (with its parameters) that unsaved work stands in the way of.
    unsaved: Option<(String, Value)>,
    /// The command that waits for Save to leave the project clean: a save that asks for its path
    /// finishes in a later pass.
    after_save: Option<(String, Value)>,
    /// The command that closes the project renders still run for.
    jobs: Option<(String, Value)>,
    /// `preset.save`'s parameters while the user is asked whether to replace their preset.
    replace: Option<Value>,
    /// The command the open prompt runs with the typed `name`.
    prompt: Option<(&'static str, Value)>,
    /// The pick asked for since the last pass, sent through the frame's host by [`show`].
    ask: Option<(FileDialog, Then)>,
    /// A project save is still in the browser's picker or waiting for the file write.
    #[cfg(any(target_arch = "wasm32", test))]
    browser_save: Option<PendingBrowserSave>,
    /// A replacement or close requested while that write was in flight. Run the guard again once
    /// the result is known, before deciding whether the project is clean enough to close.
    #[cfg(any(target_arch = "wasm32", test))]
    after_browser_write: Option<(String, Value)>,
    #[cfg(target_arch = "wasm32")]
    browser_open: Option<PendingBrowserOpen>,
    #[cfg(target_arch = "wasm32")]
    browser_export: Option<Box<loopcraft_engine::browser_export::AudioExport>>,
    /// The user already answered the unsaved-changes question for the next command.
    confirmed: bool,
    /// File ▸ Exit ran: the window closes at the end of this root pass.
    exit: bool,
    /// The close the app sent itself, which the close guard lets through.
    leaving: bool,
}

/// An import behind a question must still be the one shown in its dialog.
pub(crate) fn check_midi_import(app: &mut LoopcraftApp, shown: Option<&Value>) {
    let stale = |(id, params): &(String, Value)| id == "file.importMidi" && Some(params) != shown;
    let mut close = false;
    for pending in [&mut app.pending.jobs, &mut app.pending.unsaved] {
        if pending.take_if(|p| stale(p)).is_some() {
            close = true;
        }
    }
    if close && let Some(question) = app.dialogs.open_dialogs().into_iter().find(|d| d.key.as_deref() == Some("confirm")) {
        app.dialogs.close_by_id(question.id);
    }
    app.pending.after_save.take_if(|p| stale(p));
    app.jobs.after.take_if(|p| stale(p));
}

impl Pending {
    /// Whether the user let unsaved work go for the command now running; read once.
    pub(crate) fn take_confirmed(&mut self) -> bool {
        std::mem::take(&mut self.confirmed)
    }

    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn has_browser_save(&self) -> bool {
        self.browser_save.is_some()
    }

    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn wait_for_browser_save(&mut self, id: &str, params: Value) {
        self.after_save = None;
        self.after_browser_write = Some((id.to_owned(), params));
    }

    /// File ▸ Exit ran: the window closes at the end of the pass.
    pub(crate) fn request_exit(&mut self) {
        self.exit = true;
    }

    /// Asks for a file for `dialog`; the next root pass sends the request, and a pick asked for
    /// before then replaces this one.
    pub(crate) fn ask_file(&mut self, dialog: FileDialog, then: Then) {
        self.ask = Some((dialog, then));
    }
}

/// Opens the one-line prompt; OK runs `command` with `params` plus the typed `name`.
pub(crate) fn ask(app: &mut LoopcraftApp, title: &str, text: &str, command: &'static str, params: Value) {
    // The same question twice (a node's double click is two activations, each of which asks) is one prompt: the
    // second would replace the first's typed text.
    if app.dialogs.get_mut::<AskDialog>().is_some() && app.pending.prompt.as_ref().is_some_and(|(asked, with)| *asked == command && *with == params) {
        return;
    }
    app.dialogs.open(AskDialog { title: title.to_owned(), text: text.to_owned(), select: true });
    app.pending.prompt = Some((command, params));
}

/// Asks about the renders still running before `id` closes their project.
pub(crate) fn ask_jobs(app: &mut LoopcraftApp, id: &str, params: Value) {
    let prompt = StandardPrompt::custom("A render is still running in the background.")
        .title("Still rendering")
        .button(PromptChoice::Proceed, "Wait")
        .button(PromptChoice::Alternate, "Cancel job")
        .button(PromptChoice::Cancel, "Keep working")
        .automation_key("confirm")
        .answer_key(PromptChoice::Proceed, "wait")
        .answer_key(PromptChoice::Alternate, "canceljob")
        .answer_key(PromptChoice::Cancel, "keepworking");
    app.dialogs.open(prompt);
    (app.pending.jobs, app.pending.replace) = (Some((id.to_owned(), params)), None);
}

/// Asks about unsaved work before `id` throws it away: Save, Don't Save or Cancel.
pub(crate) fn ask_unsaved(app: &mut LoopcraftApp, id: &str, params: Value) {
    let scope = if id == "file.exit" { CloseScope::Quit } else { CloseScope::Close };
    let name = project_name(app);
    let question = UnsavedChangesDialog::new(scope, name).message("This project has changes that are not saved.").automation_key("confirm");
    app.dialogs.open(HostedUnsavedChangesDialog::new(question));
    app.pending.unsaved = Some((id.to_owned(), params));
}

/// Offers the work a session that ended badly left behind.
pub(crate) fn offer_recovery(app: &mut LoopcraftApp) {
    let Some(project) = loopcraft_engine::autosave::recovery() else { return };
    let name = if project.title.trim().is_empty() { "Untitled project".to_owned() } else { project.title.clone() };
    let age = loopcraft_engine::autosave::recovery_age().unwrap_or_default();
    let document = RecoveredDocument::new("recovery", name, age).note("Aha Downbeat did not close cleanly last time. The work that was not saved has been kept.");
    app.dialogs.open(RecoveryDialog::new(document));
}

/// Keeps the recovery copy fresh while there is unsaved work.
pub(crate) fn autosave(app: &mut LoopcraftApp, ctx: &Context) {
    let every = app.settings.autosave_secs;
    let now = ctx.input(|i| i.time);
    if now - app.last_autosave >= every {
        app.last_autosave = now;
        if let Err(e) = app.session.autosave() {
            app.status = e.to_string();
        }
    }
    if app.session.dirty {
        ctx.request_repaint_after(Duration::from_secs_f64(every));
    }
}

/// Runs once per root pass: the update flow, the dialogs, then their answers and the
/// continuations, the pick to send and the pick answered, and last the chosen exit.
pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut Ui) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        app.updates.tick(ui.ctx());
        let can_start = !app.session.dirty && !app.session.jobs.busy() && !app.transport.playing;
        match app.updates.run(&mut app.dialogs, can_start) {
            craft::update::updater::Action::Close => close_window(app, ui.ctx()),
            craft::update::updater::Action::OpenUrl(url) => request_open(ui.ctx(), OpenRequest::url(url, true)),
            _ => {}
        }
    }
    sync_about(app);
    app.dialogs.run(ui);
    answers(app, ui);
    send_pick(app, ui);
    answer_pick(app, ui);
    if std::mem::take(&mut app.pending.exit) {
        close_window(app, ui.ctx());
    }
}

/// Whether the window may close now, or the exit waits on a question. While an update replaces
/// the app's files the window stays. A close the app sent itself goes through. Unsaved work or a
/// render still running goes through File ▸ Exit, whose guard asks about it and closes once answered.
pub(crate) fn close_requested(app: &mut LoopcraftApp) -> CloseDecision {
    #[cfg(not(target_arch = "wasm32"))]
    if app.updates.is_installing() {
        return CloseDecision::Hold;
    }
    #[cfg(any(target_arch = "wasm32", test))]
    if app.pending.has_browser_save() {
        app.invoke("file.exit");
        return CloseDecision::Hold;
    }
    if std::mem::take(&mut app.pending.leaving) {
        return CloseDecision::Close;
    }
    if app.session.dirty || app.session.jobs.busy() {
        app.invoke("file.exit");
        return CloseDecision::Hold;
    }
    CloseDecision::Close
}

/// Opens the OS files the shell reports: a zip through `file.openZip`, any other through
/// `payload::open_file`, which does what the browser does with it (a project opens, a MIDI file is
/// imported, a SoundFont gets its player, audio a sampler). A file the OS gives no path for is skipped.
pub(crate) fn dropped_files(app: &mut LoopcraftApp, files: Vec<craft::ui::contract::OsFile>) {
    for path in files.into_iter().filter_map(|file| file.path) {
        let text = path.to_string_lossy().into_owned();
        if text.is_empty() {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("zip")) {
            app.invoke_with("file.openZip", json!({"path": text}));
        } else {
            crate::payload::open_file(app, &text, loopcraft_engine::library::kind_of(&path));
        }
    }
}

/// Closes the root window through the window host; the close guard lets this one through.
fn close_window(app: &mut LoopcraftApp, ctx: &Context) {
    app.pending.leaving = true;
    let _ = WindowHost::of(ctx).act(egui::ViewportId::ROOT, WindowAction::Close);
}

/// The project's name for a question about it: its title, else its file's name.
fn project_name(app: &LoopcraftApp) -> String {
    let session = &app.session;
    if !session.project.title.trim().is_empty() {
        return session.project.title.clone();
    }
    session
        .path
        .as_ref()
        .and_then(|path| std::path::Path::new(path).file_name().map(|name| name.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "Untitled project".to_owned())
}

/// Opens or closes the About dialog as `session.view.about` says, so the command and the dialog
/// agree.
fn sync_about(app: &mut LoopcraftApp) {
    let open = app.dialogs.is_open::<HostedAbout>();
    if app.session.view.about && !open {
        let links = shown_links().map(|(_, label, url)| AboutLink::new(*label, *url));
        let info = AboutInfo::new(
            app.studio_name,
            "Beats, patterns and songs. Independent Aha Studio fork of LoopCraft by the ArtCraft team and community. Links below lead to the original project.",
            // The dialog words the line ("Version {version}"): the number alone.
            env!("CARGO_PKG_VERSION"),
        )
        .links(links)
        .built_with("MIT OR Apache-2.0. The lettering is Roboto Condensed (SIL OFL 1.1).");
        // PLAN: the About dialog sets no automation key of its own (ui-patterns about.rs), so the button is keyed by its part `diagnostics` under the dialog's key, not necessarily `about.diagnostics` (tests_agent.rs:822 reads it).
        let diagnostics = FooterButton::new("Copy diagnostics", DialogRole::Other)
            .key("diagnostics")
            .tooltip("Copies the version, the system and the state of the audio engine, for a bug report");
        // Production's About is one page, one centred column: the name, the version, the blurb, the links one to a
        // line, the licence. It has no credits page (L-219).
        let about = HostedAbout::new(info, Credits::default()).layout(AboutLayout::Column).column(AboutColumn::Centred).pages(AboutPages::Single);
        app.dialogs.open(about.modeless().action(diagnostics));
    } else if !app.session.view.about
        && open
        && let Some(id) = app.dialogs.open_dialogs().into_iter().find(|d| d.key.as_deref() == Some("help.about")).map(|d| d.id)
    {
        app.dialogs.close_by_id(id);
    }
}

/// Takes the results the dialogs gave this pass and runs what each goes on to.
fn answers(app: &mut LoopcraftApp, ui: &Ui) {
    if let Some(about) = app.dialogs.get_mut::<HostedAbout>() {
        let (acted, link) = (about.take_action(), about.take_link());
        if let Some(url) = link {
            request_open(ui.ctx(), OpenRequest::url(url, true));
        }
        // What a bug report needs: the version, the system, the audio engine and the size of the project.
        if acted && let Some(report) = app.exec("help.diagnostics", json!({})) {
            ui.ctx().copy_text(serde_json::to_string_pretty(&report).unwrap_or_default());
            app.notice = "Diagnostics copied".into();
        }
    }
    if app.dialogs.take::<HostedAbout>().is_some() {
        app.session.view.about = false;
    }
    if let Some(result) = app.dialogs.take::<AskDialog>() {
        let prompt = app.pending.prompt.take();
        if let (Some(text), Some((command, mut params))) = (result.ok(), prompt) {
            set_param(&mut params, "name", json!(text.trim()));
            // Saving over a preset of one's own is asked about first.
            if command == "preset.save" && replaces_preset(app, &params) {
                ask_replace(app, params);
            } else {
                app.exec(command, params);
            }
        }
    }
    if let Some(result) = app.dialogs.take::<HostedUnsavedChangesDialog>() {
        let then = app.pending.unsaved.take();
        match (result.ok().map(|answer| answer.answer), then) {
            (Some(CloseAnswer::Save), Some((id, params))) => {
                app.invoke("file.save");
                // A save that asks for its path goes on once the pick has saved; a failed save stays put.
                if app.session.dirty {
                    app.pending.after_save = Some((id, params));
                } else {
                    app.invoke_with(&id, params);
                }
            }
            (Some(CloseAnswer::DontSave), Some((id, params))) => {
                app.pending.confirmed = true;
                app.invoke_with(&id, params);
            }
            _ => {}
        }
    }
    if let Some(result) = app.dialogs.take::<StandardPrompt>() {
        let choice = result.ok().map(|answer| answer.choice);
        let (jobs, replace) = (app.pending.jobs.take(), app.pending.replace.take());
        match (choice, jobs, replace) {
            // The command runs once the renders have ended (`jobs::show` sees to it), or now without them.
            (Some(PromptChoice::Proceed), Some(then), _) => app.jobs.after = Some(then),
            (Some(PromptChoice::Alternate), Some((id, params)), _) => {
                let _ = app.session.cancel_jobs(None);
                app.invoke_with(&id, params);
            }
            (Some(PromptChoice::Proceed), None, Some(params)) => drop(app.exec("preset.save", params)),
            _ => {}
        }
    }
    if let Some(result) = app.dialogs.take::<RecoveryDialog>() {
        match result.ok().map(|choice| choice.answer) {
            Some(RecoveryAnswer::Recover) => drop(app.exec("file.recover", json!({}))),
            Some(RecoveryAnswer::Discard) => drop(app.exec("file.discardRecovery", json!({}))),
            _ => {}
        }
    }
}

/// Asks before `preset.save` with `params` replaces a preset the user has.
fn ask_replace(app: &mut LoopcraftApp, params: Value) {
    let name = params["name"].as_str().unwrap_or_default().to_owned();
    let prompt = StandardPrompt::custom(format!("You already have a preset called \"{name}\"."))
        .title("Replace preset?")
        .button(PromptChoice::Proceed, "Replace")
        .button(PromptChoice::Cancel, "Cancel")
        .automation_key("confirm")
        .answer_key(PromptChoice::Proceed, "replace")
        .answer_key(PromptChoice::Cancel, "cancel");
    app.dialogs.open(prompt);
    (app.pending.replace, app.pending.jobs) = (Some(params), None);
}

/// Whether `preset.save` with these parameters would replace a preset the user has.
fn replaces_preset(app: &LoopcraftApp, p: &Value) -> bool {
    let (project, session) = (&app.session.project, &app.session);
    let at = |key: &str, selected: usize| p[key].as_u64().map_or(selected, |i| i as usize);
    let plugin = if p.get("slot").is_some() {
        project.mixer.get(at("insert", session.insert)).and_then(|track| track.effects.get(at("slot", 0))).map(|fx| &fx.plugin)
    } else {
        project.channels.get(at("channel", session.channel)).map(|channel| &channel.plugin)
    };
    plugin.zip(p["name"].as_str()).is_some_and(|(plugin, name)| loopcraft_engine::userpresets::find(plugin.kind, name).is_some())
}

/// Sets `params[key]`, making `params` an object first when it is none.
fn set_param(params: &mut Value, key: &str, value: Value) {
    if !params.is_object() {
        *params = json!({});
    }
    params[key] = value;
}

/// Sends the pick asked for since the last pass through the frame's host; it replaces one still
/// outstanding, which the service forgets.
fn send_pick(app: &mut LoopcraftApp, ui: &Ui) {
    let Some((dialog, then)) = app.pending.ask.take() else { return };
    #[cfg(target_arch = "wasm32")]
    {
        if dialog == FileDialog::Save && let Some(save) = app.browser_save {
            send_browser_save(app, ui.ctx(), save);
            return;
        }
        if dialog == FileDialog::Open && let Some(open) = app.browser_open {
            send_browser_open(app, ui.ctx(), open);
            return;
        }
        if let Then::Export(pending) = &then && app.browser_download.is_some() {
            send_browser_export(app, ui.ctx(), *pending);
            return;
        }
    }
    let Some(host) = Env::of(ui).view().host().cloned() else {
        app.status = "No file chooser is available here".into();
        return;
    };
    let files = host.files();
    if let Some((old, _)) = app.pick.take() {
        files.forget(old);
    }
    app.pick = Some((files.pick(dialog.request()), then));
}

/// Answers the outstanding pick once its answer has come: a chosen path runs what waited for it,
/// a cancel drops it, and a chooser that could not show or a save that failed says so. A Save the
/// Unsaved question asked for goes on once its pick has left the project clean, and is dropped when
/// the pick ended without that.
fn answer_pick(app: &mut LoopcraftApp, ui: &Ui) {
    let host = Env::of(ui).view().host().cloned();
    let answered = match (&host, app.pick.as_ref()) {
        (Some(host), Some((id, _))) => host.files().take_answer(*id),
        _ => None,
    };
    if let Some(picked) = answered
        && let Some((_, then)) = app.pick.take()
    {
        let path = match picked {
            Picked::Paths(paths) => paths.into_iter().next(),
            Picked::Saved { path, .. } => Some(path),
            Picked::Unavailable(why) => {
                app.status = format!("No file chooser could be shown ({why})");
                None
            }
            Picked::Failed(why) => {
                app.status = why;
                None
            }
            _ => None,
        };
        if let Some(path) = path {
            run_then(app, then, path);
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        answer_browser_save(app);
        answer_browser_open(app);
        advance_browser_export(app, ui.ctx());
        if app.pending.has_browser_save() {
            return;
        }
    }
    let waiting = app.pick.is_some() || app.pending.ask.is_some();
    if !app.session.dirty {
        if let Some((id, params)) = app.pending.after_save.take() {
            app.invoke_with(&id, params);
        }
    } else if !waiting {
        app.pending.after_save = None;
    }
}

#[cfg(target_arch = "wasm32")]
fn send_browser_save(app: &mut LoopcraftApp, ctx: &Context, save: crate::BrowserSave) {
    if app.pending.has_browser_save() {
        return;
    }
    // Do not let a picker already in flight replace the project under a new save.
    if app.pending.browser_open.is_some() {
        app.pending.after_save = None;
        app.status = "Finish or cancel opening the project before saving".into();
        return;
    }
    let mut pending = match loopcraft_engine::browser_document::PendingSave::prepare(&mut app.session) {
        Ok(pending) => pending,
        Err(err) => {
            app.status = err.to_string();
            return;
        }
    };
    let (send, reply) = std::sync::mpsc::channel();
    let ctx = ctx.clone();
    let bytes = std::mem::take(&mut pending.bytes);
    app.pending.browser_save = Some((pending, reply));
    save(bytes, Box::new(move |result| {
        let _ = send.send(result);
        ctx.request_repaint();
    }));
}

#[cfg(any(target_arch = "wasm32", test))]
fn answer_browser_save(app: &mut LoopcraftApp) {
    use std::sync::mpsc::TryRecvError;

    let Some((_, reply)) = &app.pending.browser_save else { return };
    let result = match reply.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return,
        Err(TryRecvError::Disconnected) => Err("The browser did not finish saving the project".to_owned()),
    };
    let Some((save, _)) = app.pending.browser_save.take() else { return };
    let (saved, status) = match result {
        Ok(true) => {
            if save.stored(&mut app.session) {
                (true, "Project sent to the browser".into())
            } else {
                (false, "An earlier version was saved; later changes are not saved".into())
            }
        }
        Ok(false) => (false, "Save cancelled".into()),
        Err(err) => (false, format!("Could not save the project: {err}")),
    };
    app.status = status;
    if !saved {
        app.pending.after_save = None;
    }
    if let Some((id, params)) = app.pending.after_browser_write.take() {
        app.invoke_with(&id, params);
    }
}

#[cfg(test)]
mod browser_save_tests {
    use super::*;
    use loopcraft_engine::browser_document::PendingSave;
    use std::sync::mpsc::{Sender, channel};

    fn hold_save(app: &mut LoopcraftApp) -> (Vec<u8>, Sender<Result<bool, String>>) {
        let mut save = PendingSave::prepare(&mut app.session).unwrap();
        let bytes = std::mem::take(&mut save.bytes);
        let (send, reply) = channel();
        app.pending.browser_save = Some((save, reply));
        (bytes, send)
    }

    #[test]
    fn a_clean_project_cannot_close_while_its_browser_write_is_pending() {
        let mut app = LoopcraftApp::new(loopcraft_engine::Session::default());
        let (_, finished) = hold_save(&mut app);
        assert!(!app.session.dirty && app.browser_leave_at_risk());
        assert!(matches!(close_requested(&mut app), CloseDecision::Hold));
        answer_browser_save(&mut app);
        assert!(!app.pending.exit && app.browser_leave_at_risk());

        finished.send(Ok(true)).unwrap();
        answer_browser_save(&mut app);
        assert!(!app.browser_leave_at_risk());
        assert!(app.pending.exit, "a clean project can close once its write finishes");
    }

    #[test]
    fn a_write_of_pre_undo_bytes_does_not_allow_a_deferred_close_or_replacement() {
        for command in ["file.exit", "file.new", "file.open"] {
            let mut app = LoopcraftApp::new(loopcraft_engine::Session::default());
            app.session.execute("transport.tempo", &json!({"bpm": 133})).unwrap();
            assert!(PendingSave::prepare(&mut app.session).unwrap().stored(&mut app.session));
            app.session.execute("transport.tempo", &json!({"bpm": 139})).unwrap();
            let (bytes, finished) = hold_save(&mut app);
            assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap()["tempo"], json!(139.0));
            app.session.execute("edit.undo", &json!({})).unwrap();
            assert_eq!(app.session.project.tempo, 133.0);
            app.invoke(command);
            assert!(app.pending.unsaved.is_none() && app.pending.ask.is_none() && !app.pending.exit);
            assert!(app.browser_leave_at_risk());

            finished.send(Ok(true)).unwrap();
            answer_browser_save(&mut app);
            assert!(!app.pending.has_browser_save());
            assert!(app.browser_leave_at_risk(), "Undo still needs saving");
            assert!(!app.pending.exit && app.pending.ask.is_none());
            assert_eq!(app.pending.unsaved.as_ref().map(|(id, _)| id.as_str()), Some(command));
            assert_eq!(app.session.project.tempo, 133.0);
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn send_browser_open(app: &mut LoopcraftApp, ctx: &Context, open: crate::BrowserOpen) {
    if app.pending.browser_open.is_some() {
        return;
    }
    let pending = loopcraft_engine::browser_document::PendingOpen::prepare(&app.session);
    let (send, reply) = std::sync::mpsc::channel();
    let ctx = ctx.clone();
    app.pending.browser_open = Some((pending, reply));
    open(Box::new(move |result| {
        let _ = send.send(result);
        ctx.request_repaint();
    }));
}

#[cfg(target_arch = "wasm32")]
fn answer_browser_open(app: &mut LoopcraftApp) {
    use std::sync::mpsc::TryRecvError;

    let Some((_, reply)) = &app.pending.browser_open else { return };
    let result = match reply.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return,
        Err(TryRecvError::Disconnected) => Err("The browser did not finish opening the project".to_owned()),
    };
    let Some((open, _)) = app.pending.browser_open.take() else { return };
    if matches!(&result, Ok(None)) {
        return;
    }
    app.status = match result.and_then(|file| {
        let Some((name, bytes)) = file else { return Ok(String::new()) };
        let warnings = open.finish(&mut app.session, &name, &bytes).map_err(|e| e.to_string())?;
        if warnings.is_empty() { Ok(format!("Opened {name}")) } else { Ok(warnings.join("; ")) }
    }) {
        Ok(status) => status,
        Err(err) => format!("Could not open the project: {err}"),
    };
}

#[cfg(target_arch = "wasm32")]
fn send_browser_export(app: &mut LoopcraftApp, ctx: &Context, pending: export::Pending) {
    use loopcraft_engine::browser_export::{self, Export};

    if app.pending.browser_export.is_some() {
        app.status = "An audio export is already rendering".into();
        return;
    }
    let result = match pending {
        export::Pending::Options { options, .. } => browser_export::prepare(&app.session, options),
        export::Pending::Score => browser_export::score(&app.session, &json!({"what": "channel"})).map(Export::Ready),
    };
    match result {
        Ok(Export::Ready(file)) => {
            if download_export(app, file) && matches!(pending, export::Pending::Options { .. }) {
                app.session.view.export = None;
            }
        }
        Ok(Export::Audio(render)) => {
            app.pending.browser_export = Some(render);
            app.session.view.export = None;
            app.status = "Rendering audio for export…".into();
            ctx.request_repaint();
        }
        Err(err) => app.status = format!("Could not export: {err}"),
    }
}

#[cfg(target_arch = "wasm32")]
fn advance_browser_export(app: &mut LoopcraftApp, ctx: &Context) {
    let Some(mut render) = app.pending.browser_export.take() else { return };
    match render.step() {
        Ok(true) => {
            app.pending.browser_export = Some(render);
            ctx.request_repaint();
        }
        Ok(false) => match render.finish() {
            Ok(file) => { download_export(app, file); }
            Err(err) => app.status = format!("Could not encode the export: {err}"),
        },
        Err(err) => app.status = format!("Could not render the export: {err}"),
    }
}

#[cfg(target_arch = "wasm32")]
fn download_export(app: &mut LoopcraftApp, file: loopcraft_engine::browser_export::File) -> bool {
    let result = app.browser_download.ok_or_else(|| "No browser download is available".to_owned())
        .and_then(|download| download(file.name, file.mime, &file.bytes));
    match result {
        Ok(()) => {
            app.status = if file.warnings.is_empty() { format!("Exported {}", file.name) } else { file.warnings.join("; ") };
            true
        }
        Err(err) => {
            app.status = format!("Could not download the export: {err}");
            false
        }
    }
}

/// Runs what waited for `path`.
fn run_then(app: &mut LoopcraftApp, then: Then, path: PathBuf) {
    let text = path.to_string_lossy().into_owned();
    match then {
        Then::Run(id, mut params, confirmed) => {
            set_param(&mut params, "path", json!(text));
            // `invoke_with` takes this word once, for this call only.
            app.pending.confirmed = confirmed;
            app.invoke_with(id, params);
        }
        Then::Set(id, mut params, field) => {
            set_param(&mut params, field, json!(text));
            app.exec(id, params);
        }
        Then::Folder(id, mut params) => {
            set_param(&mut params, "path", json!(text));
            app.exec(id, params);
        }
        Then::SoundFont(expected) => {
            if let Some(dialog) = app.session.view.midi_import.as_mut()
                && crate::midiimport::params_of(dialog) == expected
            {
                dialog.options.soundfont = text;
            }
        }
        Then::Export(pending) => export::finish(app, pending, path),
    }
}

/// The one-line prompt (renaming, a title, a template's name): a form over the text, which comes
/// selected so that typing replaces it. Keys: `prompt.text`, `prompt.ok`, `prompt.cancel`.
struct AskDialog {
    title: String,
    text: String,
    /// The text is still to be selected: asked for on the first pass only.
    select: bool,
}

impl StackDialog for AskDialog {
    type Result = String;

    fn id(&self) -> DialogId {
        dialog_id("prompt")
    }

    fn key(&self) -> Option<&str> {
        Some("prompt")
    }

    fn show(&mut self, ui: &mut Ui, _: &DialogStack) -> Option<DialogResult<String>> {
        let select = std::mem::take(&mut self.select);
        let label = self.title.clone();
        let mut open = true;
        let output = FormDialog::new(self.title.clone(), Bind::bound(&mut self.text))
            .opened(Bind::bound(&mut open))
            .alt_resets(false)
            .automation_key("prompt")
            .show(ui, |ui, _, text| {
                let _ = TextField::new(label.clone(), Bind::bound(text)).select_all(select).automation_key("prompt.text").show(ui);
                true
            });
        match (output.accepted, output.closed) {
            (Some(text), _) => Some(DialogResult::Ok(text)),
            (None, Some(_)) => Some(DialogResult::Cancel),
            (None, None) => None,
        }
    }

    fn confirm(&mut self, _: &Context) -> Option<String> {
        Some(self.text.clone())
    }

    fn json_fields(&self) -> Option<Value> {
        Some(json!({"text": self.text}))
    }

    fn set_json_field(&mut self, _: &Context, field: &str, value: Value) -> Result<(), String> {
        match (field, value.as_str()) {
            ("text", Some(text)) => {
                self.text = text.to_owned();
                Ok(())
            }
            ("text", None) => Err("`text` takes a string".to_owned()),
            _ => Err(format!("the prompt has no field `{field}`")),
        }
    }
}
