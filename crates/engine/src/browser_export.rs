//! Single-file browser exports, using the native render/encode pipeline without writing a path.

use std::sync::Arc;

use loopcraft_audio::Offline;
use loopcraft_project::Project;
use serde_json::{Value, json};

use crate::package::{Format, Range, RenderOptions, Split, check_length};
use crate::{Error, Result, Session, jobs, midiio};

const MAX_EXPORT_FRAMES: usize = 8_000_000;

pub struct File {
    pub name: &'static str,
    pub mime: &'static str,
    pub bytes: Vec<u8>,
    pub warnings: Vec<String>,
}

pub enum Export {
    Ready(File),
    Audio(Box<AudioExport>),
}

pub struct AudioExport {
    project: Arc<Project>,
    render: Offline,
    options: RenderOptions,
    name: &'static str,
    mime: &'static str,
}

/// Called from the existing export dialog. A browser download gets one file, not a folder.
pub fn prepare(session: &Session, options: RenderOptions) -> Result<Export> {
    let options = RenderOptions::default().with(&json!(options))?;
    let (name, mime) = match options.format {
        Format::Midi => {
            let mode = if options.mode == Range::Auto { Value::Null } else { json!(options.mode) };
            let split = if options.one_track { "single" } else { "byChannel" };
            return score(session, &json!({"mode": mode, "expand": options.expand, "split": split})).map(Export::Ready);
        }
        Format::Wav => ("song.wav", "audio/wav"),
        Format::Flac => ("song.flac", "audio/flac"),
        Format::Mp3 => ("song.mp3", "audio/mpeg"),
        Format::Ogg => return Err(Error::BadParam("Ogg Vorbis export is only available in the desktop app".into())),
    };
    if options.split != Split::Single {
        return Err(Error::BadParam("Export one file at a time in the browser".into()));
    }
    let (mode, span) = options.span(session)?;
    let seconds = options.seconds(session)?;
    check_length(session, seconds, options.sample_rate)?;
    if (seconds + f64::from(options.tail_secs())) * f64::from(options.sample_rate) > MAX_EXPORT_FRAMES as f64 {
        return Err(Error::BadParam("This export is too long for the browser; choose a shorter range or a lower sample rate".into()));
    }
    let mut project = (*session.project).clone();
    if !options.insert_fx {
        project.mixer.iter_mut().skip(1).for_each(|insert| insert.effects.clear());
    }
    if !options.master_fx && let Some(master) = project.mixer.first_mut() {
        master.effects.clear();
    }
    let project = Arc::new(project);
    let render = Offline::span(project.clone(), session.bank(), options.sample_rate, mode, span, options.tail_secs());
    Ok(Export::Audio(Box::new(AudioExport { project, render, options, name, mime })))
}

pub fn score(session: &Session, params: &Value) -> Result<File> {
    let (bytes, report) = midiio::export_midi_bytes(session, params, "song.mid")?;
    let warnings = report["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
    Ok(File { name: "song.mid", mime: "audio/midi", bytes, warnings })
}

impl AudioExport {
    /// Do bounded rendering work in one frame. Leave encoding for the completed render only.
    pub fn step(&mut self) -> Result<bool> {
        let remaining = MAX_EXPORT_FRAMES.saturating_sub(self.render.rendered());
        let more = self.render.step(8192.min(remaining.saturating_add(1)));
        if self.render.rendered() > MAX_EXPORT_FRAMES {
            return Err(Error::BadParam("This export is too long for the browser".into()));
        }
        Ok(more)
    }

    pub fn finish(self) -> Result<File> {
        let mut missed: Vec<_> = self.render.unloaded().map(|(place, why)| (place, why.to_owned())).collect();
        missed.sort_by_key(|(place, _)| *place);
        let warnings = jobs::unloaded(&self.project, &missed);
        let (audio, body) = self.render.finish();
        let bytes = self.options.encode(self.options.shape(audio, body))?;
        if bytes.is_empty() {
            return Err(Error::Io("The encoder did not return an audio file".into()));
        }
        Ok(File { name: self.name, mime: self.mime, bytes, warnings })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edited_pattern_can_export_wav_and_midi_without_saving_the_project() {
        let mut session = Session::default();
        session.execute("note.add", &json!({"start": 0, "key": 60, "len": 24})).unwrap();
        let options = RenderOptions { mode: Range::Pattern, sample_rate: 8000, ..RenderOptions::default() };
        let Export::Audio(mut job) = prepare(&session, options).unwrap() else { panic!("expected audio render") };
        while job.step().unwrap() {}
        let wav = job.finish().unwrap();
        assert_eq!(wav.bytes.get(..4), Some(b"RIFF".as_slice()));
        assert_eq!(wav.bytes.get(8..12), Some(b"WAVE".as_slice()));
        let Export::Ready(midi) = prepare(&session, RenderOptions { format: Format::Midi, ..options }).unwrap() else { panic!("expected MIDI bytes") };
        assert_eq!(midi.bytes.get(..4), Some(b"MThd".as_slice()));
        assert!(session.dirty);
    }
}
