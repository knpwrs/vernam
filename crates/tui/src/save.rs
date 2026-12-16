//! `/save`: copies a received file out of the app, as the GUI's Save does
//! (`download_attachments` in its conversation view): the files of the
//! newest message on screen that has any, else the newest loaded, into
//! Downloads or where the command says. Nothing is overwritten: a name
//! that's taken gets " (1)", as the GUI's save into a folder does.

use std::path::{Path, PathBuf};

use chrono::{Local, TimeZone as _};
use signal_store::{AttachmentMeta, Message};

use crate::app::OpenChat;

/// What `/save` copies, and where.
pub struct Plan {
    /// Each file's copy here, and the name to save it under.
    pub files: Vec<(PathBuf, String)>,
    pub to: Destination,
    /// Files of the message that aren't downloaded, so aren't saved.
    pub missing: usize,
}

pub enum Destination {
    /// Into a folder, under each file's own name.
    Folder(PathBuf),
    /// One file, into a folder under a name the user typed.
    File(PathBuf, String),
}

/// The GUI's `downloadable`, short of being here: not a sticker, not
/// view-once, and not in a message deleted from view.
fn savable(message: &Message) -> impl Iterator<Item = &AttachmentMeta> {
    let shown = !(message.deleted && !message.kept_deleted) && message.view_once.is_none();
    message.attachments.iter().filter(move |a| shown && !a.sticker)
}

/// The ids of the messages on screen in the last layout.
fn on_screen(chat: &OpenChat) -> Vec<i64> {
    let Some(((_, height), _, laid)) = &chat.laid else { return Vec::new() };
    let total = laid.rows.len();
    let bottom = total - chat.scroll.min(total);
    let top = bottom.saturating_sub(usize::from(*height));
    let mut starts: Vec<(usize, i64)> = laid.starts.iter().map(|(id, row)| (*row, *id)).collect();
    starts.sort_unstable();
    let mut shown = Vec::new();
    for (ix, (start, id)) in starts.iter().enumerate() {
        let end = starts.get(ix + 1).map_or(total, |(next, _)| *next);
        if *start < bottom && end > top {
            shown.push(*id);
        }
    }
    shown
}

/// The message `/save` takes files from: the newest on screen with a
/// downloaded one, else the newest loaded with one. Failing both, the
/// newest with files not downloaded yet, to say so.
pub fn pick(chat: &OpenChat) -> Option<&Message> {
    let shown = on_screen(chat);
    let downloaded = |m: &&Message| savable(m).any(|a| a.local_path.is_some());
    let mut with_files = chat.messages.iter().rev().filter(|m| savable(m).next().is_some());
    with_files
        .clone()
        .find(|m| shown.contains(&m.id) && downloaded(m))
        .or_else(|| with_files.clone().find(downloaded))
        .or_else(|| with_files.clone().find(|m| shown.contains(&m.id)))
        .or_else(|| with_files.next())
}

/// What `/save [path]` will do for `message`, or why it can't:
/// `downloads` is where it saves without a path.
pub fn plan(message: &Message, path: Option<PathBuf>, downloads: &Path) -> Result<Plan, String> {
    let at = Local.timestamp_millis_opt(message.sent_at).single().unwrap_or_else(Local::now);
    let mut files = Vec::new();
    let mut missing = 0;
    for attachment in savable(message) {
        match attachment.local_path.as_deref() {
            Some(local) => {
                let local = PathBuf::from(local);
                // Desktop's name, dated by the message (`getSuggestedFilename`).
                let name = signal_backend::saving::download_name(attachment.file_name.as_deref(), &local, at);
                files.push((local, name));
            }
            None => missing += 1,
        }
    }
    if files.is_empty() {
        return Err("Not downloaded yet: /download it first".into());
    }
    let to = match path {
        None => Destination::Folder(downloads.to_owned()),
        Some(path) if path.is_dir() => Destination::Folder(path),
        Some(_) if files.len() > 1 => return Err(format!("{} files to save: give a folder", files.len())),
        Some(path) => {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or("Give a file or folder to save to")?;
            let folder = match path.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => parent.to_owned(),
                _ => PathBuf::from("."),
            };
            Destination::File(folder, name)
        }
    };
    let folder = match &to {
        Destination::Folder(folder) | Destination::File(folder, _) => folder,
    };
    if !folder.is_dir() {
        return Err(format!("No folder {}", folder.display()));
    }
    Ok(Plan { files, to, missing })
}

/// Copies the files (slow for a big one: run it off the UI thread) and
/// says what happened, for the status line.
pub fn run(plan: Plan) -> String {
    let mut saved = Vec::new();
    let mut failed = Vec::new();
    for (source, name) in &plan.files {
        let result = match &plan.to {
            Destination::Folder(folder) => signal_backend::saving::save_copy(source, folder, name),
            Destination::File(folder, typed) => signal_backend::saving::save_copy(source, folder, typed),
        };
        match result {
            Ok(path) => saved.push(path),
            Err(error) => failed.push(format!("couldn't save {name}: {error}")),
        }
    }
    let mut said = match saved.as_slice() {
        [] => String::new(),
        [one] => format!("Saved {}", one.display()),
        many => {
            let folder = many[0].parent().map(|p| p.display().to_string()).unwrap_or_default();
            format!("Saved {} files to {folder}", many.len())
        }
    };
    let mut add = |text: String| {
        if said.is_empty() {
            let mut chars = text.chars();
            said = chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default();
        } else {
            said.push_str("; ");
            said.push_str(&text);
        }
    };
    for why in failed {
        add(why);
    }
    match plan.missing {
        0 => {}
        1 => add("1 not downloaded yet".into()),
        n => add(format!("{n} not downloaded yet")),
    }
    said
}
