//! The music: played by Own Radio itself, inside the game's process, from a folder of your
//! own files (MP3, M4A/AAC, FLAC, WAV, WMA), with Windows' own media player engine
//! (Windows.Media.Playback.MediaPlayer). No other app is opened. On a thread of its own so the
//! game's frame never waits on it.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::core::{IInspectable, Interface, HSTRING};
use windows::Foundation::TypedEventHandler;
use windows::Media::Core::MediaSource;
use windows::Media::Playback::{IMediaPlaybackSource, MediaPlayer};
use windows::Storage::{IStorageFile, StorageFile};
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

const EXTENSIONS: [&str; 7] = ["mp3", "m4a", "aac", "flac", "wav", "wma", "mp4"];

type Track = (String, String);

pub static TUNED: AtomicUsize = AtomicUsize::new(0);
static OUTPUT: Mutex<Option<(usize, MediaPlayer)>> = Mutex::new(None);

fn set_playing(id: usize, player: &MediaPlayer, play: bool) -> windows::core::Result<()> {
    let mut output = OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
    if play && TUNED.load(Relaxed) == id {
        if let Some((previous, active)) = output.as_ref() {
            if *previous != id {
                active.Pause()?;
            }
        }
        *output = Some((id, player.clone()));
        player.Play()
    } else {
        player.Pause()?;
        if output.as_ref().is_some_and(|(active, _)| *active == id) {
            *output = None;
        }
        Ok(())
    }
}

fn split_stem(path: &Path, artist_first: bool) -> (String, String) {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    stem.split_once(" - ")
        .map(|(first, second)| {
            let (artist, title) = if artist_first { (first, second) } else { (second, first) };
            (artist.trim().to_owned(), title.trim().to_owned())
        })
        .unwrap_or_else(|| (String::new(), stem))
}

#[derive(Clone, Copy, Debug)]
pub enum Command {
    /// Into a car: the music on.
    Play,
    /// Out of the car: the music off.
    Pause,
    Next,
    Previous,
    /// The song ended (from the player's own event).
    Ended,
}

pub struct Library {
    pub folder: PathBuf,
    pub shuffle: bool,
    pub artist_first: bool,
    /// 0.0 to 1.0.
    pub volume: f64,
}

pub struct Player {
    tx: Sender<Command>,
    track: Arc<Mutex<Track>>,
}

impl Player {
    pub fn start(id: usize, library: Library, say: impl Fn(String) + Send + 'static) -> Self {
        let (tx, rx) = channel();
        let ended = tx.clone();
        let track = Arc::new(Mutex::new(Track::default()));
        let current = Arc::clone(&track);
        std::thread::spawn(move || run(id, library, rx, ended, current, say));
        Self { tx, track }
    }

    /// Artist and title of the currently loaded track.
    pub fn now_playing(&self) -> Track {
        self.track.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn send(&self, command: Command) {
        let _ = self.tx.send(command);
    }
}

/// Every music file under `folder`, sorted by path.
fn scan(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut dirs = vec![folder.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str())) {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// Fisher-Yates with a xorshift seeded from the clock (no need for a better random here).
fn shuffle(list: &mut [PathBuf]) {
    let mut x = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0x9E37_79B9, |d| d.as_nanos() as u64) | 1;
    for i in (1..list.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        list.swap(i, (x % (i as u64 + 1)) as usize);
    }
}

fn track_details(path: &Path, artist: &str, title: &str, artist_first: bool) -> (Track, [&'static str; 2]) {
    let (fallback_artist, fallback_title) = split_stem(path, artist_first);
    let artist = artist.trim();
    let title = title.trim();
    // Windows may return the file stem as a display title for an untagged file.
    let title_is_stem = artist.is_empty() && path.file_stem().is_some_and(|stem| stem == title);
    let (artist, artist_source) = if artist.is_empty() { (fallback_artist.as_str(), "filename") } else { (artist, "tag") };
    let (title, title_source) = if title.is_empty() || title_is_stem { (fallback_title.as_str(), "filename") } else { (title, "tag") };
    let clean = |text: &str| text.replace(['\'', '\u{2018}', '\u{02bc}'], "\u{2019}").replace('\0', "");
    ((clean(artist), clean(title)), [artist_source, title_source])
}

fn load(player: &MediaPlayer, path: &Path, artist_first: bool, say: &impl Fn(String)) -> windows::core::Result<Track> {
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))?.get()?;
    let source = MediaSource::CreateFromStorageFile(&file.cast::<IStorageFile>()?)?;
    player.SetSource(&source.cast::<IMediaPlaybackSource>()?)?;
    let (artist, title) = file.Properties()
        .and_then(|props| props.GetMusicPropertiesAsync())
        .and_then(|op| op.get())
        .map(|props| (
            props.Artist().map(|value| value.to_string()).unwrap_or_default(),
            props.Title().map(|value| value.to_string()).unwrap_or_default(),
        ))
        .unwrap_or_default();
    let (details, [artist_source, title_source]) = track_details(path, &artist, &title, artist_first);
    say(format!("metadata: artist={:?} ({artist_source}), title={:?} ({title_source})", details.0, details.1));
    Ok(details)
}

fn run(id: usize, library: Library, rx: Receiver<Command>, ended: Sender<Command>, track: Arc<Mutex<Track>>, say: impl Fn(String)) {
    // SAFETY: this thread's own apartment, for the WinRT calls below.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    let player = match MediaPlayer::new() {
        Ok(p) => p,
        Err(e) => {
            say(format!("Windows' media player is not there ({e}): no music"));
            return;
        }
    };
    // Not shown in Windows' media overlay: it is the game's radio, not an app.
    if let Ok(manager) = player.CommandManager() {
        let _ = manager.SetIsEnabled(false);
    }
    if let Err(error) = player.SetVolume(library.volume) {
        say(format!("audio: could not set volume ({error})"));
    }
    let _ = player.MediaEnded(&TypedEventHandler::<MediaPlayer, IInspectable>::new(move |_, _| {
        let _ = ended.send(Command::Ended);
        Ok(())
    }));

    let mut songs = Vec::new();
    let mut at = 0usize;
    let mut loaded = false;
    let mut playing = false;
    loop {
        let command = match rx.recv_timeout(Duration::from_secs(3600)) {
            Ok(c) => c,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        // The folder is read again each time music starts with none loaded (files may be added).
        if matches!(command, Command::Pause) && loaded {
            if let Err(error) = set_playing(id, &player, false) {
                say(format!("Pause: {error}"));
            }
            playing = false;
            continue;
        }
        if songs.is_empty() || (!loaded && matches!(command, Command::Play)) {
            songs = scan(&library.folder);
            if library.shuffle {
                shuffle(&mut songs);
            }
            at = 0;
            if songs.is_empty() {
                say(format!("audio: no supported tracks in {}", library.folder.display()));
            } else if !loaded {
                say(format!("audio: {} local tracks found", songs.len()));
            }
        }
        if songs.is_empty() {
            continue;
        }
        let step = match command {
            Command::Next | Command::Ended => Some(1isize),
            Command::Previous => Some(-1),
            // N13: Pause with none loaded cues the first song, paused (its artist and title known early).
            Command::Play | Command::Pause if !loaded => Some(0),
            _ => None,
        };
        if let Some(step) = step {
            at = (at as isize + step).rem_euclid(songs.len() as isize) as usize;
            // A file that will not play (DRM, damaged) is skipped, up to the whole list once.
            let mut tries = 0;
            loop {
                match load(&player, &songs[at], library.artist_first, &say) {
                    Ok(details) => {
                        loaded = true;
                        *track.lock().unwrap_or_else(|e| e.into_inner()) = details;
                        break;
                    }
                    Err(e) => {
                        say(format!("{} does not play ({e}): skipped", songs[at].display()));
                        tries += 1;
                        if tries >= songs.len() {
                            loaded = false;
                            break;
                        }
                        at = (at + if step < 0 { songs.len() - 1 } else { 1 }) % songs.len();
                    }
                }
            }
            if !loaded {
                continue;
            }
        }
        let play = match command {
            Command::Pause => false,
            // Next, Previous or the end of a song while paused stay paused.
            Command::Next | Command::Previous | Command::Ended => playing,
            Command::Play => true,
        };
        let done = set_playing(id, &player, play);
        if let Err(e) = done {
            say(format!("{command:?}: {e}"));
        }
        playing = play;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_tags_and_preserves_apostrophes() {
        let path = Path::new("FFFF - Caballero ft O'Neil.mp3");
        assert_eq!(track_details(path, "", "", false), (("Caballero ft O\u{2019}Neil".into(), "FFFF".into()), ["filename", "filename"]));
        assert_eq!(track_details(path, "Tagged artist", "L\u{2019}histoire", true), (("Tagged artist".into(), "L\u{2019}histoire".into()), ["tag", "tag"]));
        assert_eq!(track_details(path, "", "FFFF - Caballero ft O'Neil", false).0, ("Caballero ft O\u{2019}Neil".into(), "FFFF".into()));
        assert_eq!(track_details(path, "", "Tagged title", false).1, ["filename", "tag"]);
    }

    #[test]
    fn supports_artist_first_filenames() {
        let path = Path::new("Alpha Wann - L'Histoire d'un type bien.mp3");
        assert_eq!(track_details(path, "", "", true).0, ("Alpha Wann".into(), "L\u{2019}Histoire d\u{2019}un type bien".into()));
    }
}
