//! Project saves in a browser have no local path, and finish asynchronously.

use std::sync::Arc;

use loopcraft_project::Project;

use crate::{Error, Result, Session, commands};

/// Limit both the browser's file read and the subsequent JSON parse.
pub const MAX_PROJECT_BYTES: usize = 64 << 20;

/// The project that was open when the browser chooser was shown.
pub struct PendingOpen(Arc<Project>);

impl PendingOpen {
    pub fn prepare(session: &Session) -> Self {
        Self(Arc::clone(&session.project))
    }

    /// Reuse the native project replacement and rendering setup, without claiming a local path.
    pub fn finish(self, session: &mut Session, name: &str, bytes: &[u8]) -> Result<Vec<String>> {
        if !Arc::ptr_eq(&self.0, &session.project) || session.jobs.busy() {
            return Err(Error::BadParam("The project changed while the file chooser was open; open the file again".into()));
        }
        if bytes.len() > MAX_PROJECT_BYTES {
            return Err(Error::BadParam("The project is too large to open in the browser".into()));
        }
        let project = commands::decode_project(name, bytes)?;
        let warnings = session.replace_project(project, None);
        crate::midiio::follow_channel(session);
        crate::pianoroll::follow(session);
        session.revision += 1;
        session.rack_revision = session.revision;
        session.mixer_revision = session.revision;
        session.sync();
        Ok(warnings)
    }
}

/// Bytes offered to the browser and the exact project snapshot they came from.
/// Dropping a pending save (cancel or failure) cannot change the session.
pub struct PendingSave {
    pub bytes: Vec<u8>,
    project: Arc<Project>,
}

impl PendingSave {
    /// Serialize with the same format as native Save, without marking the project as saved.
    pub fn prepare(session: &mut Session) -> Result<Self> {
        let bytes = commands::project_bytes(session)?;
        if bytes.len() > MAX_PROJECT_BYTES {
            return Err(Error::BadParam("The project is too large to save and reopen in the browser".into()));
        }
        Ok(Self { bytes, project: Arc::clone(&session.project) })
    }

    /// Call only after the browser reports a successful write or takes a download.
    /// Leave later edits unsaved if the project changed while the browser was busy.
    pub fn stored(self, session: &mut Session) -> bool {
        if !Arc::ptr_eq(&self.project, &session.project) {
            return false;
        }
        session.dirty = false;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cancelling_does_not_mark_a_project_saved() {
        let mut session = Session::default();
        session.execute("transport.tempo", &json!({"bpm": 133})).unwrap();
        let save = PendingSave::prepare(&mut session).unwrap();
        let project: Project = serde_json::from_slice(&save.bytes).unwrap();
        assert_eq!(project.tempo, 133.0);
        drop(save);
        assert!(session.dirty);
        assert!(session.path.is_none());
    }

    #[test]
    fn opening_valid_bytes_replaces_the_project_but_failed_open_does_not() {
        let mut source = Session::default();
        source.execute("transport.tempo", &json!({"bpm": 133})).unwrap();
        let bytes = PendingSave::prepare(&mut source).unwrap().bytes;
        let mut session = Session::default();
        session.execute("transport.tempo", &json!({"bpm": 139})).unwrap();
        assert!(PendingOpen::prepare(&session).finish(&mut session, "broken.loopproj", b"{").is_err());
        assert!(session.dirty);
        assert_eq!(session.project.tempo, 139.0);
        let stale = PendingOpen::prepare(&session);
        session.execute("transport.tempo", &json!({"bpm": 140})).unwrap();
        assert!(stale.finish(&mut session, "project.loopproj", &bytes).is_err());
        assert!(session.dirty);
        PendingOpen::prepare(&session).finish(&mut session, "project.loopproj", &bytes).unwrap();
        assert_eq!(session.project.tempo, 133.0);
        assert!(!session.dirty && session.path.is_none());
    }

    #[test]
    fn a_delayed_write_does_not_clear_later_edits() {
        let mut session = Session::default();
        session.execute("transport.tempo", &json!({"bpm": 133})).unwrap();
        let earlier = PendingSave::prepare(&mut session).unwrap();
        session.execute("transport.tempo", &json!({"bpm": 139})).unwrap();
        assert!(!earlier.stored(&mut session));
        assert!(session.dirty);
        let latest = PendingSave::prepare(&mut session).unwrap();
        assert!(latest.stored(&mut session));
        assert!(!session.dirty);
        assert!(session.path.is_none());
    }
}
