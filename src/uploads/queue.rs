use super::*;
use std::{
    cell::Cell,
    os::windows::fs::OpenOptionsExt,
    sync::{Arc, Mutex, mpsc},
    time::Instant,
};

#[derive(Clone, PartialEq, Default)]
pub struct Row {
    pub local: Option<PathBuf>,
    pub id: u64,
    pub name: String,
    pub status: String,
    pub link: Option<String>,
    pub percent: Option<u8>,
    pub active: bool,
    pub failed: bool,
}
impl Row {
    fn completed(r: &UploadResult) -> Self {
        Self {
            local: r.local.clone(),
            name: r.name.clone(),
            status: String::new(),
            link: Some(r.link.clone()),
            ..Default::default()
        }
    }
}
struct Job {
    id: u64,
    path: Option<PathBuf>,
    settings: Settings,
    cancel: Arc<AtomicBool>,
}
type Rows = Arc<Mutex<Arc<Vec<Row>>>>;
type Notify = Arc<dyn Fn(Option<String>) + Send + Sync>;
pub struct Queue {
    tx: Option<mpsc::SyncSender<Job>>,
    rows: Rows,
    notify: Notify,
    controls: Vec<(u64, Arc<AtomicBool>)>,
    next: u64,
}

impl Queue {
    pub fn new(notify: impl Fn(Option<String>) + Send + Sync + 'static) -> Self {
        Self {
            tx: None,
            rows: Default::default(),
            notify: Arc::new(notify),
            controls: vec![],
            next: 1,
        }
    }
    pub fn snapshot(&self) -> Arc<Vec<Row>> {
        self.rows.lock().unwrap().clone()
    }
    pub fn cancel(&self, id: u64) {
        if let Some((_, flag)) = self.controls.iter().find(|v| v.0 == id) {
            flag.store(true, Ordering::Relaxed)
        }
    }
    pub fn start(&mut self) {
        if self.tx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::sync_channel(16);
        let rows = self.rows.clone();
        let notify = self.notify.clone();
        if std::thread::Builder::new()
            .name("clip-uploads".into())
            .spawn(move || worker(rx, rows, notify))
            .is_ok()
        {
            self.tx = Some(tx)
        }
    }
    pub fn submit(&mut self, path: Option<PathBuf>, settings: &Settings) {
        self.start();
        self.controls.retain(|(_, flag)| Arc::strong_count(flag) > 1);
        let id = self.next;
        self.next += 1;
        let cancel = Arc::new(AtomicBool::new(false));
        let name = path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "S3 connection test".into());
        let mut rows = self.rows.lock().unwrap();
        let list = Arc::make_mut(&mut rows);
        let local = path.clone();
        let job = Job {
            id,
            path,
            settings: settings.clone(),
            cancel: cancel.clone(),
        };
        let sent = self.tx.as_ref().is_some_and(|tx| tx.try_send(job).is_ok());
        if sent {
            self.controls.push((id, cancel))
        }
        list.insert(
            0,
            Row {
                local,
                id,
                name,
                status: if sent { "Queued" } else { "Queue full or unavailable" }.into(),
                active: sent,
                failed: !sent,
                ..Default::default()
            },
        );
        trim(list);
    }
}
fn trim(rows: &mut Vec<Row>) {
    let (mut history, mut other) = (0, 0);
    rows.retain(|r| {
        if r.active {
            true
        } else if r.link.is_some() {
            history += 1;
            history <= 100
        } else {
            other += 1;
            other <= 12
        }
    });
}
fn worker(rx: mpsc::Receiver<Job>, rows: Rows, notify: Notify) {
    let mut archive = Archive::load();
    {
        let mut lock = rows.lock().unwrap();
        let list = Arc::make_mut(&mut lock);
        match &archive {
            Ok(a) => list.extend(a.history.iter().enumerate().map(|(i, r)| Row {
                id: u64::MAX - i as u64,
                ..Row::completed(r)
            })),
            Err(e) => list.push(Row {
                name: "Upload history".into(),
                status: e.message(),
                failed: true,
                ..Default::default()
            }),
        }
    }
    notify(None);
    for job in rx {
        let update = |change: &dyn Fn(&mut Row)| {
            let mut guard = rows.lock().unwrap();
            let list = Arc::make_mut(&mut guard);
            if let Some(row) = list.iter_mut().find(|r| r.id == job.id) {
                change(row)
            }
            trim(list);
            drop(guard);
            notify(None)
        };
        let mut link = None;
        let outcome = match archive.as_mut() {
            Ok(a) => run(&job, a, &update),
            Err(_) => Err(Error::Storage),
        };
        let saved = archive.as_ref().is_ok_and(|a| a.save().is_ok());
        match outcome {
            Ok(Some(done)) => {
                if job.settings.copy_link {
                    link = Some(done.link.clone())
                }
                update(&|row| {
                    *row = Row {
                        id: job.id,
                        ..Row::completed(&done)
                    };
                    if !saved {
                        row.status = "Could not save history".into()
                    }
                });
                if let Some(url) = link {
                    notify(Some(url))
                }
            }
            Ok(None) => update(&|row| {
                row.active = false;
                row.status = "Connected · bucket accessible".into()
            }),
            Err(e) => update(&|row| {
                row.active = false;
                row.failed = e != Error::Cancelled;
                row.percent = None;
                row.status = if row.status == "Queued" {
                    e.message()
                } else {
                    format!("{} · {}", row.status, e.message())
                }
            }),
        }
    }
}

fn run(job: &Job, archive: &mut Archive, update: &dyn Fn(&dyn Fn(&mut Row))) -> Result<Option<UploadResult>> {
    if job.cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    let mut ctx = Context {
        settings: &job.settings,
        archive,
        clip: None,
        transport: &http::WinHttp,
        cancelled: &job.cancel,
        provider: Custom,
        progress: &|_| {},
    };
    let Some(path) = &job.path else {
        update(&|row| row.status = "Testing S3".into());
        return s3::test(&mut ctx).map(|_| None);
    };
    let file = File::options()
        .read(true)
        .share_mode(1)
        .open(path)
        .map_err(|_| Error::Local)?;
    let size = file.metadata().map_err(|_| Error::Local)?.len();
    let name = path.file_name().ok_or(Error::Local)?.to_string_lossy().into_owned();
    if name.contains(['"', '\r', '\n']) {
        return Err(Error::Local);
    }
    let clip = Clip { file, name, size };
    let last = Cell::new(Instant::now());
    let progress = |n: u64| {
        if last.get().elapsed() >= Duration::from_millis(250) || n == size {
            let pct = (n.saturating_mul(100) / size).min(99) as u8;
            update(&|row| row.percent = Some(pct));
            last.set(Instant::now());
        }
    };
    ctx.clip = Some(&clip);
    ctx.progress = &progress;
    let mut done = dispatch(&mut ctx, |p, ctx| {
        update(&|row| {
            row.status = p.capabilities().name.into();
            row.percent = Some(0)
        });
        p.upload(ctx)
    })?;
    done.local = Some(path.clone());
    archive.history.push_front(done);
    archive.history.truncate(100);
    Ok(archive.history.front().cloned())
}
