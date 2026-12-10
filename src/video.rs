use crate::{
    auth::cookie_token,
    codex::Codex,
    config::Config,
    model::{Message, new_id, now},
    store::{Store, atomic_write},
    web::{ApiError, App},
};
use anyhow::{Context, Result, bail, ensure};
use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path as FilePath, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    process::Command,
    sync::Mutex,
    time::timeout,
};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

const MAX_UPLOAD: usize = 30 * 1024 * 1024;
const WORK_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Clone)]
pub(crate) struct Desk {
    store: Arc<Store>,
    config: Config,
    root: PathBuf,
    work: Arc<Mutex<()>>,
    login: Arc<Mutex<LoginFlow>>,
}

#[derive(Default)]
enum LoginFlow {
    #[default]
    Idle,
    Pending {
        owner: String,
        challenge: Option<Challenge>,
    },
    Failed,
}

#[derive(Clone, Serialize)]
struct Challenge {
    url: String,
    code: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Transcribing,
    Review,
    Rendering,
    Ready,
    UploadFailed,
    RenderFailed,
}

#[derive(Serialize, Deserialize)]
struct Video {
    id: Uuid,
    title: String,
    created: u64,
    phase: Phase,
    cues: Vec<Cue>,
    script: String,
    #[serde(default)]
    direction: String,
    #[serde(default)]
    synthetic: bool,
    #[serde(default)]
    automatic: bool,
    #[serde(default)]
    versions: Vec<Version>,
    #[serde(default)]
    revision: Option<Revision>,
    error: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Version {
    id: Uuid,
    changes: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Revision {
    base: Uuid,
    changes: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Cue {
    start: f64,
    end: f64,
    text: String,
}

#[derive(Deserialize)]
struct Approval {
    script: String,
    captions: Vec<String>,
    #[serde(default)]
    direction: String,
}

impl Desk {
    pub(crate) fn new(app: &App) -> Self {
        Self {
            store: app.store.clone(),
            config: app.config.clone(),
            root: app.store.root.join("videos"),
            work: Arc::new(Mutex::new(())),
            login: Arc::new(Mutex::new(LoginFlow::Idle)),
        }
    }

    fn enabled(&self) -> Result<(), ApiError> {
        self.config
            .video_worker
            .as_ref()
            .map(|_| ())
            .ok_or_else(ApiError::missing)
    }

    fn directory(&self, id: Uuid) -> PathBuf {
        self.root.join(id.to_string())
    }

    fn save(&self, video: &Video) -> Result<()> {
        atomic_write(
            &self.directory(video.id).join("project.json"),
            &serde_json::to_vec(video)?,
        )
    }

    fn load(&self, id: Uuid, idle: bool) -> Result<Video, ApiError> {
        let path = self.directory(id).join("project.json");
        let bytes = std::fs::read(path).map_err(|_| ApiError::missing())?;
        let mut video: Video = serde_json::from_slice(&bytes).map_err(anyhow::Error::from)?;
        if video.versions.is_empty() && self.directory(id).join("video.mp4").is_file() {
            video.versions.push(Version {
                id: Uuid::nil(),
                changes: None,
            });
        }
        if idle && matches!(video.phase, Phase::Transcribing | Phase::Rendering) {
            video.phase = if video.phase == Phase::Transcribing {
                Phase::UploadFailed
            } else {
                Phase::RenderFailed
            };
            video.error =
                Some("The studio restarted before this job finished. You can try again.".into());
        }
        Ok(video)
    }

    fn busy(&self) -> bool {
        self.work.try_lock().is_err()
    }

    fn connected(&self) -> bool {
        self.config.mock
            || (self.root.join(".connected").is_file()
                && self
                    .config
                    .codex_home
                    .as_ref()
                    .is_some_and(|path| path.join("auth.json").is_file()))
    }

    async fn login_state(&self, owner: &str) -> Value {
        match &*self.login.lock().await {
            LoginFlow::Pending {
                owner: initiator,
                challenge,
            } if initiator == owner => json!({"status":"pending", "challenge":challenge}),
            LoginFlow::Pending { .. } => json!({"status":"in_progress"}),
            _ if self.connected() => json!({"status":"connected"}),
            LoginFlow::Failed => json!({"status":"failed"}),
            LoginFlow::Idle => json!({"status":"disconnected"}),
        }
    }

    async fn authorize(&self) -> Result<()> {
        std::fs::create_dir_all(&self.root)?;
        let home = self
            .config
            .codex_home
            .as_ref()
            .context("missing dedicated Codex home")?;
        std::fs::create_dir_all(home)?;
        let mut codex = Codex::start(&self.config, &self.root).await?;
        if codex.rpc("account/read", json!({})).await?["account"]["type"] != "chatgpt" {
            let login = codex
                .rpc("account/login/start", json!({"type":"chatgptDeviceCode"}))
                .await?;
            let login_id = login["loginId"].as_str().context("missing login ID")?;
            let url = login["verificationUrl"]
                .as_str()
                .context("missing verification link")?;
            let code = login["userCode"]
                .as_str()
                .context("missing verification code")?;
            ensure!(
                url == "https://auth.openai.com/codex/device"
                    || url == "https://auth.openai.com/codex/device/",
                "unexpected verification URL"
            );
            ensure!(
                !code.is_empty()
                    && code.len() <= 24
                    && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
                "invalid verification code"
            );
            if let LoginFlow::Pending { challenge, .. } = &mut *self.login.lock().await {
                *challenge = Some(Challenge {
                    url: url.into(),
                    code: code.into(),
                });
            }
            loop {
                let event = codex.event().await?;
                if event["method"] == "account/login/completed"
                    && event["params"]["loginId"] == login_id
                {
                    ensure!(
                        event["params"]["success"] == true,
                        "device sign-in expired or was declined"
                    );
                    break;
                }
            }
        }
        ensure!(
            codex.rpc("account/read", json!({})).await?["account"]["type"] == "chatgpt",
            "ChatGPT sign-in required"
        );
        atomic_write(&self.root.join(".connected"), b"chatgpt")
    }

    async fn run_worker(&self, directory: &FilePath, stage: &str) -> Result<()> {
        let mut worker = Command::new("python3");
        worker
            .arg(
                self.config
                    .video_worker
                    .as_ref()
                    .context("video unavailable")?,
            )
            .arg(stage)
            .current_dir(directory)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        if stage == "synthesize" {
            worker.env(
                "POCKET_SPEECH_CONFIG",
                self.root
                    .parent()
                    .context("missing data directory")?
                    .join(".elevenlabs.json"),
            );
        }
        if self.config.mock {
            worker.arg("--mock");
        }
        ensure!(
            timeout(WORK_TIMEOUT, worker.status())
                .await
                .context("video worker timed out")??
                .success(),
            "video worker failed"
        );
        Ok(())
    }

    async fn transcribe(&self, video: &mut Video) -> Result<()> {
        let dir = self.directory(video.id);
        self.run_worker(
            &dir,
            if video.synthetic {
                "synthesize"
            } else {
                "transcribe"
            },
        )
        .await?;
        video.cues = serde_json::from_slice(&std::fs::read(dir.join("transcript.json"))?)?;
        ensure!(!video.cues.is_empty(), "no speech detected");
        video.phase = Phase::Review;
        Ok(())
    }

    async fn render(&self, video: &mut Video) -> Result<()> {
        let dir = self.directory(video.id);
        let previous = video
            .revision
            .as_ref()
            .map(|revision| -> Result<Value> {
                let path = version_directory(&dir, revision.base).join("storyboard.json");
                Ok(serde_json::from_slice(&std::fs::read(path).context(
                    "The selected version has no saved storyboard.",
                )?)?)
            })
            .transpose()?;
        let plan = if self.config.mock {
            json!({"scenes":[{"cue":0,"headline":"A VOICEOVER TEST","accent":"IT WORKS","world":"night","art":[{"kind":"round","x":168,"y":135,"w":65,"h":125,"color":"cream"},{"kind":"line","x":200,"y":260,"w":200,"h":315,"color":"mint"},{"kind":"line","x":146,"y":315,"w":252,"h":315,"color":"mint"}]}]})
        } else {
            timeout(WORK_TIMEOUT, self.storyboard(video, previous))
                .await
                .context("storyboard timed out")??
        };
        let staging = tempfile::tempdir_in(&dir)?;
        let job = staging.path();
        std::fs::hard_link(dir.join("narration.wav"), job.join("narration.wav"))?;
        atomic_write(
            &job.join("approved.json"),
            &serde_json::to_vec(&video.cues)?,
        )?;
        atomic_write(&job.join("storyboard.json"), &serde_json::to_vec(&plan)?)?;
        self.run_worker(job, "render").await?;
        ensure!(
            job.join("video.mp4").metadata()?.len() > 0,
            "empty video export"
        );
        let version = Uuid::new_v4();
        let target = version_directory(&dir, version);
        std::fs::create_dir_all(target.parent().context("missing versions directory")?)?;
        std::fs::remove_file(job.join("narration.wav"))?;
        std::fs::remove_file(job.join("approved.json"))?;
        std::fs::rename(job, target)?;
        video.versions.push(Version {
            id: version,
            changes: video.revision.take().map(|revision| revision.changes),
        });
        video.phase = Phase::Ready;
        Ok(())
    }

    async fn storyboard(&self, video: &Video, previous: Option<Value>) -> Result<Value> {
        let mut codex = Codex::start(&self.config, &self.root).await?;
        let account = codex
            .rpc("account/read", json!({"refreshToken":true}))
            .await?;
        if account["account"]["type"] != "chatgpt" {
            let _ = std::fs::remove_file(self.root.join(".connected"));
            bail!("ChatGPT sign-in expired. Reconnect your account and try again.");
        }
        let thread = codex
            .rpc(
                "thread/start",
                json!({
                    "ephemeral":true,"cwd":self.root,"approvalPolicy":"never","sandbox":"read-only",
                    "developerInstructions":include_str!("../video/storyboard.txt")
                }),
            )
            .await?;
        let thread_id = thread["thread"]["id"]
            .as_str()
            .context("missing storyboard thread")?;
        let text = serde_json::to_string(
            &json!({"agreed_script":video.script,"timed_captions":video.cues,
                "visual_direction":video.direction,"previous_storyboard":previous,
                "requested_changes":video.revision.as_ref().map(|revision| &revision.changes)}),
        )?;
        let schema: Value = serde_json::from_str(include_str!("../video/storyboard.schema.json"))?;
        let turn = codex
            .rpc(
                "turn/start",
                json!({
                    "threadId":thread_id,"input":[{"type":"text","text":text}],"outputSchema":schema
                }),
            )
            .await?;
        let turn_id = turn["turn"]["id"]
            .as_str()
            .context("missing storyboard turn")?;
        let mut answer = None;
        loop {
            let event = codex.event().await?;
            let p = &event["params"];
            if p["threadId"] != thread_id {
                continue;
            }
            match event["method"].as_str() {
                Some("item/completed")
                    if p["turnId"] == turn_id && p["item"]["type"] == "agentMessage" =>
                {
                    answer = p["item"]["text"].as_str().map(str::to_owned);
                }
                Some("turn/completed") if p["turn"]["id"] == turn_id => {
                    if p["turn"]["status"] != "completed" {
                        let message = p["turn"]["error"]["message"]
                            .as_str()
                            .unwrap_or("Codex could not finish the storyboard.");
                        bail!("{}", message.chars().take(400).collect::<String>());
                    }
                    let text = answer.context("Codex returned no storyboard")?;
                    ensure!(text.len() <= 128 * 1024, "storyboard too large");
                    return serde_json::from_str(&text)
                        .context("Codex returned an invalid storyboard");
                }
                _ => {}
            }
        }
    }

    fn launch(&self, mut video: Video, guard: tokio::sync::OwnedMutexGuard<()>) {
        let desk = self.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let result = async {
                if video.phase == Phase::Transcribing {
                    desk.transcribe(&mut video).await?;
                    if !video.automatic {
                        return Ok(());
                    }
                    video.phase = Phase::Rendering;
                    desk.save(&video)?;
                }
                desk.render(&mut video).await
            }
            .await;
            let transcription = video.phase == Phase::Transcribing;
            if let Err(error) = result {
                tracing::warn!(video_id = %video.id, stage = if transcription { "transcribe" } else { "render" }, "video job failed");
                video.phase = if transcription {
                    Phase::UploadFailed
                } else {
                    Phase::RenderFailed
                };
                video.error = Some(if transcription && video.synthetic {
                    "ElevenLabs could not prepare this voiceover. Try again or use a shorter script.".into()
                } else if transcription {
                    "Could not transcribe this voiceover. Try again or upload a recording with clear speech, up to three minutes long.".into()
                } else {
                    error.to_string()
                });
            }
            if let Err(error) = desk.save(&video) {
                tracing::error!(%error, "could not save video project");
            }
        });
    }

    fn reserve(&self) -> Result<tokio::sync::OwnedMutexGuard<()>, ApiError> {
        self.work.clone().try_lock_owned().map_err(|_| {
            ApiError(
                StatusCode::CONFLICT,
                "The studio is already processing a video. Try again when it finishes.".into(),
            )
        })
    }
}

pub(crate) fn public_routes(enabled: bool) -> Router<App> {
    if !enabled {
        return Router::new();
    }
    Router::new()
        .route(
            "/videos",
            get(|| async { Html(include_str!("../public/videos.html")) }),
        )
        .route(
            "/videos.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../public/videos.js"),
                )
            }),
        )
        .route(
            "/videos.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../public/videos.css"),
                )
            }),
        )
}

pub(crate) fn private_routes(desk: Desk) -> Router<App> {
    Router::new()
        .route("/api/video/account", get(account).post(connect))
        .route(
            "/api/videos",
            get(list)
                .post(create)
                .layer(DefaultBodyLimit::max(MAX_UPLOAD + 64 * 1024)),
        )
        .route("/api/videos/voiceover", post(synthesize))
        .route("/api/chats/{id}/videos", post(from_chat))
        .route("/api/videos/{id}/retry", post(retry_automatic))
        .route("/api/videos/{id}", get(read))
        .route("/api/videos/{id}/transcribe", post(retry))
        .route("/api/videos/{id}/render", post(approve))
        .route("/api/videos/{id}/revise", post(revise))
        .route("/api/videos/{id}/media", get(media))
        .with_state(desk)
}

fn owner(headers: &HeaderMap) -> Result<&str, ApiError> {
    headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(cookie_token)
        .ok_or_else(|| {
            ApiError(
                StatusCode::UNAUTHORIZED,
                "Unlock Creative Desk first.".into(),
            )
        })
}

async fn account(State(desk): State<Desk>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    desk.enabled()?;
    Ok(Json(desk.login_state(owner(&headers)?).await))
}

async fn connect(State(desk): State<Desk>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    desk.enabled()?;
    let owner = owner(&headers)?.to_owned();
    let mut flow = desk.login.lock().await;
    if !desk.connected() && !matches!(*flow, LoginFlow::Pending { .. }) {
        *flow = LoginFlow::Pending {
            owner: owner.clone(),
            challenge: None,
        };
        let auth = desk.clone();
        tokio::spawn(async move {
            let success = match timeout(Duration::from_secs(15 * 60), auth.authorize()).await {
                Ok(Ok(())) => true,
                Ok(Err(error)) => {
                    tracing::warn!(%error, "ChatGPT device sign-in failed");
                    false
                }
                Err(_) => false,
            };
            *auth.login.lock().await = if success {
                LoginFlow::Idle
            } else {
                LoginFlow::Failed
            };
        });
    }
    drop(flow);
    Ok(Json(desk.login_state(&owner).await))
}

#[derive(Serialize)]
struct Summary {
    synthetic: bool,
    id: Uuid,
    title: String,
    created: u64,
    phase: Phase,
}

async fn list(State(desk): State<Desk>) -> Result<Json<Vec<Summary>>, ApiError> {
    desk.enabled()?;
    let mut projects = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&desk.root) {
        for entry in entries.flatten() {
            if let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|name| Uuid::parse_str(name).ok())
                && let Ok(v) = desk.load(id, !desk.busy())
            {
                projects.push(Summary {
                    synthetic: v.synthetic,
                    id,
                    title: v.title,
                    created: v.created,
                    phase: v.phase,
                });
            }
        }
    }
    projects.sort_by_key(|v| std::cmp::Reverse(v.created));
    Ok(Json(projects))
}

async fn read(State(desk): State<Desk>, Path(id): Path<Uuid>) -> Result<Json<Video>, ApiError> {
    desk.enabled()?;
    Ok(Json(desk.load(id, !desk.busy())?))
}

async fn create(State(desk): State<Desk>, mut form: Multipart) -> Result<Json<Value>, ApiError> {
    desk.enabled()?;
    std::fs::create_dir_all(&desk.root).map_err(anyhow::Error::from)?;
    let staging = tempfile::tempdir_in(&desk.root).map_err(anyhow::Error::from)?;
    let mut title = String::new();
    let mut script = String::new();
    let mut uploaded = false;
    while let Some(mut field) = form
        .next_field()
        .await
        .map_err(|_| ApiError::bad("Invalid or oversized upload."))?
    {
        match field.name() {
            Some("title") => {
                title = field
                    .text()
                    .await
                    .map_err(|_| ApiError::bad("Invalid title."))?
            }
            Some("script") => {
                script = field
                    .text()
                    .await
                    .map_err(|_| ApiError::bad("Invalid script."))?
            }
            Some("voiceover") if !uploaded => {
                let mut file = tokio::fs::File::create(staging.path().join("voiceover"))
                    .await
                    .map_err(anyhow::Error::from)?;
                let mut size = 0;
                while let Some(chunk) = field
                    .chunk()
                    .await
                    .map_err(|_| ApiError::bad("Invalid or oversized recording."))?
                {
                    size += chunk.len();
                    if size > MAX_UPLOAD {
                        return Err(ApiError::bad("Voiceovers must be 30 MB or smaller."));
                    }
                    file.write_all(&chunk).await.map_err(anyhow::Error::from)?;
                }
                uploaded = size > 0;
            }
            _ => return Err(ApiError::bad("Unexpected upload field.")),
        }
    }
    let title = title.trim();
    if !uploaded
        || title.is_empty()
        || title.chars().count() > 100
        || title.chars().any(char::is_control)
        || script.len() > 16000
    {
        return Err(ApiError::bad(
            "Enter a title and select an audio recording. Scripts can be up to 16,000 bytes.",
        ));
    }
    let guard = desk.reserve()?;
    let id = Uuid::new_v4();
    let video = Video {
        id,
        title: title.into(),
        created: crate::model::now(),
        phase: Phase::Transcribing,
        direction: String::new(),
        synthetic: false,
        automatic: false,
        versions: Vec::new(),
        revision: None,
        cues: Vec::new(),
        script,
        error: None,
    };
    atomic_write(
        &staging.path().join("project.json"),
        &serde_json::to_vec(&video).map_err(anyhow::Error::from)?,
    )?;
    std::fs::rename(staging.path(), desk.directory(id)).map_err(anyhow::Error::from)?;
    desk.launch(video, guard);
    Ok(Json(json!({"id":id})))
}

pub(crate) fn speech_enabled(config: &Config, data: &FilePath) -> bool {
    config.video_worker.is_some() && (config.mock || data.join(".elevenlabs.json").is_file())
}

#[derive(Deserialize)]
struct VoiceoverRequest {
    id: Uuid,
    title: String,
    script: String,
}

async fn synthesize(
    State(desk): State<Desk>,
    Json(body): Json<VoiceoverRequest>,
) -> Result<Json<Value>, ApiError> {
    desk.enabled()?;
    let data = desk.root.parent().context("missing data directory")?;
    if !speech_enabled(&desk.config, data) {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "ElevenLabs voiceover is awaiting setup.".into(),
        ));
    }
    let title = body.title.trim();
    let script = body.script.trim();
    if title.is_empty()
        || title.chars().count() > 100
        || title.chars().any(char::is_control)
        || script.is_empty()
        || script.chars().count() > 3500
    {
        return Err(ApiError::bad(
            "Enter a title and a spoken script of up to 3,500 characters.",
        ));
    }
    if let Ok(existing) = desk.load(body.id, !desk.busy()) {
        return if existing.synthetic {
            Ok(Json(json!({"id":body.id})))
        } else {
            Err(ApiError::bad("Choose a new project ID."))
        };
    }
    let guard = desk.reserve()?;
    if desk.directory(body.id).exists() {
        return Err(ApiError::bad("Choose a new project ID."));
    }
    std::fs::create_dir_all(&desk.root).map_err(anyhow::Error::from)?;
    let staging = tempfile::tempdir_in(&desk.root).map_err(anyhow::Error::from)?;
    let video = Video {
        id: body.id,
        title: title.into(),
        created: crate::model::now(),
        phase: Phase::Transcribing,
        direction: String::new(),
        synthetic: true,
        automatic: false,
        versions: Vec::new(),
        revision: None,
        cues: Vec::new(),
        script: script.into(),
        error: None,
    };
    atomic_write(
        &staging.path().join("project.json"),
        &serde_json::to_vec(&video).map_err(anyhow::Error::from)?,
    )?;
    std::fs::rename(staging.path(), desk.directory(body.id)).map_err(anyhow::Error::from)?;
    desk.launch(video, guard);
    Ok(Json(json!({"id":body.id})))
}

#[derive(Deserialize)]
struct ChatScript {
    id: Uuid,
    text: String,
}

async fn from_chat(
    State(desk): State<Desk>,
    Path(chat_id): Path<String>,
    Json(body): Json<ChatScript>,
) -> Result<Json<Value>, ApiError> {
    desk.enabled()?;
    let text = body.text.trim();
    if text.is_empty() || text.chars().count() > 3500 {
        return Err(ApiError::bad("Send a script of up to 3,500 characters."));
    }
    let chat = desk
        .store
        .read(&chat_id)
        .await
        .map_err(|_| ApiError::missing())?;
    if chat
        .messages
        .iter()
        .any(|message| message.video_id == Some(body.id))
    {
        return Ok(Json(json!({"id":body.id})));
    }
    if !speech_enabled(&desk.config, &desk.store.root) {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "ElevenLabs is awaiting setup. Your script is still in the composer.".into(),
        ));
    }
    if !desk.connected() {
        return Err(ApiError::bad(
            "Connect ChatGPT in Video studio first, then send your script.",
        ));
    }
    let guard = desk.reserve()?;
    if desk.directory(body.id).exists() {
        return Err(ApiError::bad("Send the script with a new request ID."));
    }

    std::fs::create_dir_all(&desk.root).map_err(anyhow::Error::from)?;
    let staging = tempfile::tempdir_in(&desk.root).map_err(anyhow::Error::from)?;
    let video = Video {
        id: body.id,
        title: chat.title,
        created: now(),
        phase: Phase::Transcribing,
        direction: String::new(),
        synthetic: true,
        automatic: true,
        versions: Vec::new(),
        revision: None,
        cues: Vec::new(),
        script: text.into(),
        error: None,
    };
    atomic_write(
        &staging.path().join("project.json"),
        &serde_json::to_vec(&video).map_err(anyhow::Error::from)?,
    )?;
    let directory = desk.directory(body.id);
    std::fs::rename(staging.path(), &directory).map_err(anyhow::Error::from)?;
    let result = desk
        .store
        .update(&chat_id, |chat| {
            ensure!(!chat.busy(), "Wait for the current chat reply.");
            ensure!(
                chat.messages.len() <= 998,
                "Start a new conversation to make another video."
            );
            chat.messages.extend([
                Message {
                    id: new_id(),
                    role: "user".into(),
                    text: text.into(),
                    media_ids: vec![],
                    created_at: now(),
                    job_id: None,
                    script: None,
                    video_id: None,
                },
                Message {
                    id: new_id(),
                    role: "assistant".into(),
                    text: String::new(),
                    media_ids: vec![],
                    created_at: now(),
                    job_id: None,
                    script: None,
                    video_id: Some(video.id),
                },
            ]);
            Ok(())
        })
        .await;
    if let Err(error) = result {
        let _ = std::fs::remove_dir_all(directory);
        return Err(error.into());
    }
    desk.launch(video, guard);
    Ok(Json(json!({"id":body.id})))
}

async fn retry_automatic(
    State(desk): State<Desk>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    desk.enabled()?;
    let guard = desk.reserve()?;
    let mut video = desk.load(id, true)?;
    if !video.automatic
        || !video.versions.is_empty()
        || !matches!(video.phase, Phase::UploadFailed | Phase::RenderFailed)
    {
        return Err(ApiError::bad("This video is unavailable for retry."));
    }
    if !desk.connected() {
        return Err(ApiError::bad(
            "Connect ChatGPT in Video studio before retrying.",
        ));
    }
    if video.phase == Phase::UploadFailed {
        video.phase = Phase::Transcribing;
    } else {
        video.phase = Phase::Rendering;
    }
    video.error = None;
    desk.save(&video)?;
    desk.launch(video, guard);
    Ok(Json(json!({"id":id})))
}

async fn retry(State(desk): State<Desk>, Path(id): Path<Uuid>) -> Result<Json<Value>, ApiError> {
    desk.enabled()?;
    let guard = desk.reserve()?;
    let mut video = desk.load(id, true)?;
    if video.phase != Phase::UploadFailed {
        return Err(ApiError::bad(
            "This recording is already transcribed or processing.",
        ));
    }
    video.phase = Phase::Transcribing;
    video.error = None;
    desk.save(&video)?;
    desk.launch(video, guard);
    Ok(Json(json!({"ok":true})))
}

async fn approve(
    State(desk): State<Desk>,
    Path(id): Path<Uuid>,
    Json(body): Json<Approval>,
) -> Result<Json<Value>, ApiError> {
    desk.enabled()?;
    if !desk.connected() {
        return Err(ApiError::bad(
            "Connect your ChatGPT account before rendering.",
        ));
    }
    let guard = desk.reserve()?;
    let mut video = desk.load(id, true)?;
    if !video.versions.is_empty() || !matches!(video.phase, Phase::Review | Phase::RenderFailed) {
        return Err(ApiError::bad(
            "This project is already processing or finished.",
        ));
    }
    let script = body.script.trim();
    if script.is_empty()
        || script.len() > 16000
        || body.captions.len() != video.cues.len()
        || body.captions.iter().any(|text| {
            text.trim().is_empty()
                || text.chars().count() > 160
                || text.chars().any(char::is_control)
        })
    {
        return Err(ApiError::bad(
            "Approve a script and keep each timed caption between 1 and 160 characters.",
        ));
    }
    video.direction = visual_notes(&body.direction, false)?;
    video.script = script.into();
    for (cue, text) in video.cues.iter_mut().zip(body.captions) {
        cue.text = text.trim().into();
    }
    video.phase = Phase::Rendering;
    video.error = None;
    desk.save(&video)?;
    desk.launch(video, guard);
    Ok(Json(json!({"ok":true})))
}

fn visual_notes(text: &str, required: bool) -> Result<String, ApiError> {
    let text = text.trim();
    if (required && text.is_empty())
        || text.chars().count() > 2000
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(ApiError::bad(
            "Enter up to 2,000 characters describing the visuals.",
        ));
    }
    Ok(text.into())
}

fn version_directory(project: &FilePath, version: Uuid) -> PathBuf {
    if version.is_nil() {
        project.to_path_buf()
    } else {
        project.join("versions").join(version.to_string())
    }
}

async fn revise(
    State(desk): State<Desk>,
    Path(id): Path<Uuid>,
    Json(mut revision): Json<Revision>,
) -> Result<Json<Value>, ApiError> {
    desk.enabled()?;
    if !desk.connected() {
        return Err(ApiError::bad(
            "Connect your ChatGPT account before rendering.",
        ));
    }
    revision.changes = visual_notes(&revision.changes, true)?;
    let guard = desk.reserve()?;
    let mut video = desk.load(id, true)?;
    if !matches!(video.phase, Phase::Ready | Phase::RenderFailed)
        || !video
            .versions
            .iter()
            .any(|version| version.id == revision.base)
    {
        return Err(ApiError::bad("Choose a finished version to revise."));
    }
    video.revision = Some(revision);
    video.phase = Phase::Rendering;
    video.error = None;
    desk.save(&video)?;
    desk.launch(video, guard);
    Ok(Json(json!({"ok":true})))
}

#[derive(Deserialize)]
struct MediaQuery {
    download: Option<u8>,
    audio: Option<u8>,
    version: Option<Uuid>,
}

async fn media(
    State(desk): State<Desk>,
    Path(id): Path<Uuid>,
    Query(query): Query<MediaQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    desk.enabled()?;
    let video = desk.load(id, !desk.busy())?;
    let dir = desk.directory(id);
    let (dir, name, mime) = if query.audio == Some(1) && !video.cues.is_empty() {
        (dir, "narration.wav", "audio/wav")
    } else if query.audio.is_none() {
        let version = match query.version {
            Some(id) => video.versions.iter().find(|version| version.id == id),
            None => video.versions.last(),
        }
        .ok_or_else(ApiError::missing)?;
        (
            version_directory(&dir, version.id),
            "video.mp4",
            "video/mp4",
        )
    } else {
        return Err(ApiError::missing());
    };
    let mut file = tokio::fs::File::open(dir.join(name))
        .await
        .map_err(|_| ApiError::missing())?;
    let length = file.metadata().await.map_err(anyhow::Error::from)?.len();
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::ACCEPT_RANGES, "bytes");
    if query.download == Some(1) {
        response = response.header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{name}\""),
        );
    }
    if let Some(range) = headers.get(header::RANGE) {
        let Some((start, end)) = range
            .to_str()
            .ok()
            .and_then(|value| byte_range(value, length))
        else {
            return Ok(response
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{length}"))
                .body(Body::empty())
                .map_err(anyhow::Error::from)?);
        };
        file.seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(anyhow::Error::from)?;
        let size = end - start + 1;
        return Ok(response
            .status(StatusCode::PARTIAL_CONTENT)
            .header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{end}/{length}"),
            )
            .header(header::CONTENT_LENGTH, size)
            .body(Body::from_stream(ReaderStream::new(file.take(size))))
            .map_err(anyhow::Error::from)?);
    }
    Ok(response
        .header(header::CONTENT_LENGTH, length)
        .body(Body::from_stream(ReaderStream::new(file)))
        .map_err(anyhow::Error::from)?)
}

fn byte_range(value: &str, length: u64) -> Option<(u64, u64)> {
    let last = length.checked_sub(1)?;
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    let (start, end) = if start.is_empty() {
        (length.saturating_sub(end.parse().ok()?), last)
    } else {
        (
            start.parse().ok()?,
            if end.is_empty() {
                last
            } else {
                end.parse::<u64>().ok()?.min(last)
            },
        )
    };
    (start <= end).then_some((start, end))
}
