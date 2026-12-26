use crate::session::{self, Discovery, FileKey, Preview, Session};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc::{self, Receiver, Sender},
    },
    thread,
};

const PAGE: usize = 16;
type Metadata = HashMap<PathBuf, (FileKey, Option<Session>)>;
pub type IndexCache = Arc<Mutex<Metadata>>;
pub type DiscoveryCache = Arc<Mutex<Discovery>>;

pub struct Batch {
    pub sessions: Vec<Session>,
    pub revealed: Vec<PathBuf>,
    pub remaining: bool,
    pub waiting: bool,
}

pub struct Index {
    pub next: Sender<()>,
    pub batches: Receiver<Batch>,
}

impl Index {
    pub fn new(
        root: PathBuf,
        revealed: HashSet<PathBuf>,
        cache: IndexCache,
        discovery: DiscoveryCache,
    ) -> Self {
        Self::start(root, revealed, cache, discovery, HashSet::new())
    }

    pub fn excluding(root: PathBuf, known: HashSet<PathBuf>) -> Self {
        Self::start(
            root,
            HashSet::new(),
            Default::default(),
            Default::default(),
            known,
        )
    }

    fn start(
        root: PathBuf,
        revealed: HashSet<PathBuf>,
        cache: IndexCache,
        discovery: DiscoveryCache,
        known: HashSet<PathBuf>,
    ) -> Self {
        let (next, requests) = mpsc::channel();
        let (results, batches) = mpsc::sync_channel(2);
        thread::spawn(move || {
            let files = discovery.lock().unwrap().files(&root, &revealed);
            let (initial, older): (Vec<_>, Vec<_>) = files
                .into_iter()
                .filter(|file| !known.contains(&file.path))
                .partition(|file| file.recent() || revealed.contains(&file.path));
            let mut initial = initial.into_iter().peekable();
            let mut older = older.into_iter().peekable();
            let mut first = true;
            loop {
                let mut revealed = Vec::new();
                let page: Vec<_> = if first || initial.peek().is_some() {
                    first = false;
                    initial.by_ref().take(PAGE).collect()
                } else {
                    if requests.recv().is_err() {
                        break;
                    }
                    let page: Vec<_> = older.by_ref().take(PAGE).collect();
                    revealed.extend(page.iter().map(|file| file.path.clone()));
                    page
                };
                let mut sessions = Vec::new();
                for file in page {
                    let hit = cache
                        .lock()
                        .unwrap()
                        .get(&file.path)
                        .filter(|(key, _)| *key == file)
                        .map(|(_, session)| session.clone());
                    let session = hit.unwrap_or_else(|| {
                        let session = session::metadata(file.clone());
                        if session.is_some() {
                            cache
                                .lock()
                                .unwrap()
                                .insert(file.path.clone(), (file, session.clone()));
                        }
                        session
                    });
                    if let Some(session) = session {
                        sessions.push(session);
                    }
                }
                let remaining = older.peek().is_some();
                let waiting = initial.peek().is_some();
                if results
                    .send(Batch {
                        sessions,
                        revealed,
                        remaining,
                        waiting,
                    })
                    .is_err()
                    || (!remaining && !waiting)
                {
                    break;
                }
            }
        });
        Self { next, batches }
    }
}

pub type PreviewCache = VecDeque<(FileKey, Arc<Preview>)>;

pub struct Previews {
    generation: Arc<AtomicUsize>,
    requests: Sender<(usize, FileKey)>,
    pub results: Receiver<(FileKey, Arc<Preview>)>,
}

impl Previews {
    pub fn new(cache: Arc<Mutex<PreviewCache>>) -> Self {
        let (requests, pending) = mpsc::channel::<(usize, FileKey)>();
        let (ready, results) = mpsc::channel();
        let generation = Arc::new(AtomicUsize::new(0));
        let current = generation.clone();
        thread::spawn(move || {
            while let Ok((mut id, mut file)) = pending.recv() {
                while let Ok(request) = pending.try_recv() {
                    (id, file) = request;
                }
                let cancelled = || id != current.load(Relaxed);
                if cancelled() {
                    continue;
                }
                let hit = {
                    let mut cache = cache.lock().unwrap();
                    cache
                        .iter()
                        .position(|(key, _)| *key == file)
                        .and_then(|i| cache.remove(i))
                        .map(|(_, preview)| preview)
                };
                let preview = if let Some(hit) = hit {
                    hit
                } else {
                    let Some(result) = session::preview(&file.path, cancelled) else {
                        continue;
                    };
                    Arc::new(
                        result.unwrap_or_else(|_| Preview::notice("Session file unavailable.")),
                    )
                };
                if cancelled() {
                    continue;
                }
                let preview = match FileKey::read(file.path.clone()) {
                    Ok(current) if current == file => {
                        let mut cache = cache.lock().unwrap();
                        if cache.len() >= 24 {
                            cache.pop_front();
                        }
                        cache.push_back((file.clone(), preview.clone()));
                        preview
                    }
                    Ok(_) => continue,
                    Err(_) => Arc::new(Preview::notice("Session file unavailable.")),
                };
                if ready.send((file, preview)).is_err() {
                    break;
                }
            }
        });
        Self {
            generation,
            requests,
            results,
        }
    }

    pub fn cancel(&self) {
        self.generation.fetch_add(1, Relaxed);
    }

    pub fn select(&self, file: &FileKey) {
        let id = self.generation.fetch_add(1, Relaxed) + 1;
        let _ = self.requests.send((id, file.clone()));
    }
}

impl Drop for Previews {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{self, File, FileTimes},
        time::{Duration, SystemTime},
    };

    #[test]
    fn old_files_are_loaded_one_page_at_a_time() {
        let directory = tempfile::tempdir().unwrap();
        for i in 0..PAGE + 5 {
            let path = directory.path().join(format!("{i}.jsonl"));
            fs::write(&path, br#"{"type":"session","cwd":"/tmp/project"}"#).unwrap();
            if i > 0 {
                File::open(path)
                    .unwrap()
                    .set_times(
                        FileTimes::new()
                            .set_modified(SystemTime::now() - Duration::from_secs(4 * 86_400)),
                    )
                    .unwrap();
            }
        }
        let cache = IndexCache::default();
        let index = Index::new(
            directory.path().to_owned(),
            HashSet::new(),
            cache.clone(),
            DiscoveryCache::default(),
        );
        let wait = Duration::from_secs(2);
        let first = index.batches.recv_timeout(wait).unwrap();
        assert_eq!(first.sessions.len(), 1);
        assert!(first.remaining && !first.waiting);
        assert_eq!(cache.lock().unwrap().len(), 1);
        index.next.send(()).unwrap();
        let second = index.batches.recv_timeout(wait).unwrap();
        assert_eq!(second.sessions.len(), PAGE);
        assert!(second.remaining && !second.waiting);
        index.next.send(()).unwrap();
        let last = index.batches.recv_timeout(wait).unwrap();
        assert_eq!(last.sessions.len(), 4);
        assert!(!last.remaining);
    }

    #[test]
    fn an_archive_only_starts_without_reading_any_session() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("old.jsonl");
        fs::write(&path, br#"{"type":"session","cwd":"/tmp/project"}"#).unwrap();
        File::open(path)
            .unwrap()
            .set_times(
                FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(4 * 86_400)),
            )
            .unwrap();
        let cache = IndexCache::default();
        let index = Index::new(
            directory.path().to_owned(),
            HashSet::new(),
            cache.clone(),
            DiscoveryCache::default(),
        );
        let first = index.batches.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(first.remaining && first.sessions.is_empty());
        assert!(cache.lock().unwrap().is_empty());
        assert!(
            index
                .batches
                .recv_timeout(Duration::from_millis(40))
                .is_err()
        );
        index.next.send(()).unwrap();
        let page = index.batches.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(page.sessions.len(), 1);
        assert_eq!(page.revealed.len(), 1);
        assert!(!page.remaining);
    }
}
