use regex::Regex;
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;
use std::error::Error;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf, MAIN_SEPARATOR};
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};

const BASE_URL: &str = "https://raw.githubusercontent.com/wootguy/pmodels/master/database/sc";
const DB_FILE: &str = "models.db";
const CONFIG_FILE: &str = "config.json";

type Res<T> = Result<T, Box<dyn Error>>;

// ==================== CONFIG ====================

#[derive(Deserialize)]
struct Config {
    unrar_tool: String,
    search_dirs: Vec<String>,
    install_dir: String,
    temp_dir: String,
    log_dir: String,
    scan_timeout: f64,
}

fn load_config() -> Res<Config> {
    if !Path::new(CONFIG_FILE).exists() {
        return Err("config.json not found!".into());
    }
    let text = fs::read_to_string(CONFIG_FILE)?;
    Ok(serde_json::from_str(&text)?)
}

// ==================== DATABASE ====================

struct Db {
    conn: Connection,
}

impl Db {
    fn open() -> Res<Self> {
        let conn = Connection::open(DB_FILE)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS requested_models (
                model_name TEXT PRIMARY KEY,
                status TEXT,
                installed_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE IF NOT EXISTS installed_folders (
                folder_name TEXT PRIMARY KEY,
                installed_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
            );",
        )?;
        Ok(Self { conn })
    }

    fn is_model_requested(&self, model_name: &str) -> Res<bool> {
        let mut stmt = self
            .conn
            .prepare("SELECT model_name FROM requested_models WHERE model_name = ?1")?;
        Ok(stmt.exists([model_name])?)
    }

    fn mark_model_requested(&self, model_name: &str, status: &str) -> Res<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO requested_models (model_name, status) VALUES (?1, ?2)",
            [model_name, status],
        )?;
        Ok(())
    }

    fn is_folder_installed(&self, folder_name: &str) -> Res<bool> {
        let mut stmt = self
            .conn
            .prepare("SELECT folder_name FROM installed_folders WHERE folder_name = ?1")?;
        Ok(stmt.exists([folder_name])?)
    }

    fn mark_folder_installed(&self, folder_name: &str) -> Res<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO installed_folders (folder_name) VALUES (?1)",
            [folder_name],
        )?;
        Ok(())
    }
}

// ==================== HELPERS ====================

fn get_repo_id(model_name: &str) -> u64 {
    let mut hash_val: u64 = 0;
    for c in model_name.chars() {
        hash_val = ((hash_val << 5) - hash_val) + c as u64;
        hash_val %= 15_485_863;
    }
    hash_val % 32
}

fn is_empty_value(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
    }
}

// Keeps model names safe to use as a directory name
fn sanitize(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    if s.is_empty() {
        "model".to_string()
    } else {
        s
    }
}

fn find_model_folders(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut subdirs = Vec::new();
    let mut has_mdl = false;

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            subdirs.push(path);
        } else if path
            .extension()
            .map(|e| e.eq_ignore_ascii_case("mdl"))
            .unwrap_or(false)
        {
            has_mdl = true;
        }
    }

    if has_mdl {
        out.push(root.to_path_buf());
    }
    for dir in subdirs {
        find_model_folders(&dir, out);
    }
}

fn copy_dir_all(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_all(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

// ==================== APP ====================

struct App {
    cfg: Config,
    db: Db,
    client: reqwest::blocking::Client,
    hashes: Value,
    sources: Value,
}

impl App {
    fn folder_exists_on_disk(&self, folder_name: &str) -> bool {
        self.cfg
            .search_dirs
            .iter()
            .any(|dir| Path::new(dir).join(folder_name).exists())
    }

    fn find_md5_in_hashes(&self, model_name: &str) -> Option<String> {
        let wanted = model_name.to_lowercase();
        self.hashes.as_object()?.iter().find_map(|(md5, models)| {
            let found = models
                .as_array()?
                .iter()
                .any(|m| m.as_str().map(|s| s.to_lowercase() == wanted).unwrap_or(false));
            found.then(|| md5.clone())
        })
    }

    fn get_md5_from_wootdata(&self, model_name: &str) -> Res<Option<String>> {
        let lower = model_name.to_lowercase();
        let repo_id = get_repo_id(&lower);
        let url = format!(
            "https://wootdata.github.io/scmodels_data_{repo_id}/models/player/{lower}/{lower}.json"
        );
        let resp = self.client.get(&url).send()?;
        if resp.status().as_u16() != 200 {
            return Ok(None);
        }
        let json: Value = resp.json()?;
        Ok(json.get("md5").and_then(Value::as_str).map(String::from))
    }

    fn extract_file(&self, filepath: &Path, extract_to: &Path) -> Res<()> {
        let name = filepath.to_string_lossy().to_lowercase();

        if name.ends_with(".zip") {
            let file = File::open(filepath)?;
            zip::ZipArchive::new(file)?.extract(extract_to)?;
        } else if name.ends_with(".rar") {
            // unrar needs the destination to end with a path separator
            let mut dest = extract_to.to_string_lossy().into_owned();
            if !dest.ends_with(MAIN_SEPARATOR) {
                dest.push(MAIN_SEPARATOR);
            }
            let output = Command::new(&self.cfg.unrar_tool)
                .args(["x", "-y", "-o+", "--"])
                .arg(filepath)
                .arg(&dest)
                .output()?;
            if !output.status.success() {
                let text = String::from_utf8_lossy(&output.stdout);
                let tail = text.lines().last().unwrap_or("").trim().to_string();
                return Err(format!("unrar failed ({}): {tail}", output.status).into());
            }
        }
        Ok(())
    }

    fn download_and_install(&self, model_name: &str) -> Res<bool> {
        if self.db.is_model_requested(model_name)? {
            println!("  [SKIP] {model_name} already processed");
            return Ok(true);
        }

        println!("  [*] Searching: {model_name}");

        let md5 = match self.find_md5_in_hashes(model_name) {
            Some(m) => m,
            None => {
                println!("  [NOT FOUND IN HASHES] trying wootdata...");
                match self.get_md5_from_wootdata(model_name)? {
                    Some(m) => {
                        println!("  [FOUND VIA WOOTDATA] md5: {m}");
                        m
                    }
                    None => {
                        println!("  [NOT FOUND] {model_name}");
                        self.db.mark_model_requested(model_name, "not_found")?;
                        return Ok(false);
                    }
                }
            }
        };

        let source_list: Vec<String> = match self.sources.get(md5.as_str()).and_then(Value::as_array) {
            Some(list) => list
                .iter()
                .filter_map(|s| s.as_str().map(String::from))
                .collect(),
            None => {
                println!("  [NO SOURCE] {model_name}");
                self.db.mark_model_requested(model_name, "no_source")?;
                return Ok(false);
            }
        };

        if let Some(rest) = source_list.iter().find_map(|s| s.strip_prefix("gb:")) {
            let gb_id = rest.split(':').next().unwrap_or("");
            let result = self.install_from_gamebanana(model_name, gb_id);
            if result.is_err() {
                let _ = fs::remove_dir_all(&self.cfg.temp_dir);
            }
            return result;
        }

        Ok(false)
    }

    fn install_from_gamebanana(&self, model_name: &str, gb_id: &str) -> Res<bool> {
        let api = format!(
            "https://api.gamebanana.com/Core/Item/Data?itemtype=Mod&itemid={gb_id}&fields=Files().aFiles()"
        );
        let data: Value = self.client.get(&api).send()?.json()?;

        let files = match data.get(0) {
            Some(f) if !is_empty_value(f) => f,
            _ => {
                println!("  [TRASHED] gb:{gb_id}");
                self.db.mark_model_requested(model_name, "trashed")?;
                return Ok(false);
            }
        };

        let first_file = files
            .as_object()
            .and_then(|o| o.values().next())
            .ok_or("unexpected file list format")?;
        let url = first_file
            .get("_sDownloadUrl")
            .and_then(Value::as_str)
            .ok_or("missing download url")?;
        let raw_name = first_file
            .get("_sFile")
            .and_then(Value::as_str)
            .ok_or("missing file name")?;
        let filename = Path::new(raw_name)
            .file_name()
            .ok_or("invalid file name")?
            .to_owned();

        println!("  [DOWNLOADING] {}...", filename.to_string_lossy());

        let temp_dir = Path::new(&self.cfg.temp_dir);
        fs::create_dir_all(temp_dir)?;
        let filepath = temp_dir.join(&filename);

        let mut resp = self.client.get(url).send()?.error_for_status()?;
        let total = resp.content_length().unwrap_or(0);
        let mut downloaded: u64 = 0;
        let mut last_pct: u64 = u64::MAX;
        let mut buf = [0u8; 8192];

        {
            let mut out = File::create(&filepath)?;
            loop {
                let n = resp.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n])?;
                downloaded += n as u64;
                if total > 0 {
                    let pct = downloaded * 100 / total;
                    if pct != last_pct {
                        last_pct = pct;
                        print!("\r  Progress: {pct}%");
                        let _ = io::stdout().flush();
                    }
                }
            }
        }

        println!("\n  [EXTRACTING]...");
        let extract_path = temp_dir.join(sanitize(model_name));
        fs::create_dir_all(&extract_path)?;

        if let Err(e) = self.extract_file(&filepath, &extract_path) {
            println!("  [ERROR] Failed to extract: {e}");
            let _ = fs::remove_dir_all(temp_dir);
            self.db.mark_model_requested(model_name, "extract_error")?;
            return Ok(false);
        }

        let mut model_folders = Vec::new();
        find_model_folders(&extract_path, &mut model_folders);

        if model_folders.is_empty() {
            println!("  [NO MDL FOUND] {model_name}");
            let _ = fs::remove_dir_all(temp_dir);
            self.db.mark_model_requested(model_name, "no_mdl")?;
            return Ok(false);
        }

        for folder in &model_folders {
            let Some(folder_name) = folder.file_name().map(|n| n.to_string_lossy().into_owned())
            else {
                continue;
            };

            if self.db.is_folder_installed(&folder_name)? || self.folder_exists_on_disk(&folder_name)
            {
                println!("  [SKIP] {folder_name} already exists");
                self.db.mark_folder_installed(&folder_name)?;
                continue;
            }

            let dest = Path::new(&self.cfg.install_dir).join(&folder_name);
            copy_dir_all(folder, &dest)?;
            self.db.mark_folder_installed(&folder_name)?;
            println!("  [INSTALLED] {folder_name}");
        }

        let _ = fs::remove_dir_all(temp_dir);
        self.db.mark_model_requested(model_name, "installed")?;
        Ok(true)
    }
}

// ==================== LOG WATCHER ====================

fn get_latest_log(log_dir: &str) -> Option<PathBuf> {
    fs::read_dir(log_dir)
        .ok()?
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("console-") && name.ends_with(".log")
        })
        .filter_map(|e| {
            let modified = e.metadata().ok()?.modified().ok()?;
            Some((modified, e.path()))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, path)| path)
}

fn watch_log(app: &App) -> Res<()> {
    let model_re = Regex::new(r"\[AF2P\] Player .+ model is (.+)")?;

    let log_path = match get_latest_log(&app.cfg.log_dir) {
        Some(p) => p,
        None => {
            println!("Log file not found!");
            return Ok(());
        }
    };

    println!("Watching: {}", log_path.display());
    println!("{}", "-".repeat(40));

    let mut models: Vec<String> = Vec::new();
    let mut scan_count = 0;
    let mut last_model_time: Option<Instant> = None;

    let mut file = File::open(&log_path)?;
    file.seek(SeekFrom::End(0))?;
    let mut reader = BufReader::new(file);
    let mut line_buf: Vec<u8> = Vec::new();

    loop {
        let n = reader.read_until(b'\n', &mut line_buf)?;
        let complete = line_buf.ends_with(b"\n");

        if n == 0 || !complete {
            sleep(Duration::from_millis(100));

            if let Some(t) = last_model_time {
                if !models.is_empty() && t.elapsed().as_secs_f64() > app.cfg.scan_timeout {
                    scan_count += 1;
                    println!("\n{}", "=".repeat(40));
                    println!("Scan #{scan_count} - {} models found", models.len());
                    println!("{}", "=".repeat(40));
                    println!("[*] Starting downloads...");
                    println!("{}", "-".repeat(40));

                    for model in &models {
                        if let Err(e) = app.download_and_install(model) {
                            println!("  [ERROR] {model}: {e}");
                        }
                    }

                    println!("\n[ALL DONE]");
                    println!("{}", "-".repeat(40));
                    models.clear();
                    last_model_time = None;
                }
            }
            continue;
        }

        let line = String::from_utf8_lossy(&line_buf).into_owned();
        line_buf.clear();

        if let Some(caps) = model_re.captures(&line) {
            let model = caps[1].trim().to_string();
            if !models.contains(&model) {
                models.push(model.clone());
                last_model_time = Some(Instant::now());
                println!("  [{}] {model}", models.len());
            }
        }
    }
}

// ==================== MAIN ====================

fn run() -> Res<()> {
    let cfg = load_config()?;
    let db = Db::open()?;

    let client = reqwest::blocking::Client::builder()
        .user_agent("uhs-model-downloader")
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(600))
        .build()?;

    println!("[*] Loading database from GitHub...");
    let hashes: Value = client
        .get(format!("{BASE_URL}/hashes.json"))
        .send()?
        .error_for_status()?
        .json()?;
    let sources: Value = client
        .get(format!("{BASE_URL}/sources.json"))
        .send()?
        .error_for_status()?
        .json()?;
    println!("[*] Database loaded!");
    println!("{}", "-".repeat(40));

    let app = App {
        cfg,
        db,
        client,
        hashes,
        sources,
    };
    watch_log(&app)
}

fn main() {
    if let Err(e) = run() {
        eprintln!("[ERROR] {e}");
        std::process::exit(1);
    }
}
