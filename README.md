# UHS Model Downloader

A Rust utility that monitors Sven Co-op console logs for requested player models, then downloads and installs matching models into the configured player-model directory.

The application loads model data from GitHub, resolves download sources through GameBanana, extracts ZIP or RAR archives, and copies folders containing `.mdl` files to the installation directory.

## Features

- Monitors the latest `console-*.log` file in the configured log directory.
- Detects model names from log lines matching `[AF2P] Player ... model is <model-name>`.
- Groups detected models and starts processing after the configured quiet period.
- Downloads available models from GameBanana.
- Supports ZIP and RAR archives.
- Uses SQLite to track processed models and installed folders.
- Checks configured search directories to avoid installing folders that are already present.
- Installs only extracted folders that contain `.mdl` files.

## Requirements

- Windows
- [Rust and Cargo](https://rustup.rs/)
- Access to the UHS server setup and its plugin, which provides the model information this downloader expects in the game log:
  ```text
  [AF2P] Player ... model is <model-name>
  ```
- An internet connection to access model databases and download sources.
- WinRAR's `UnRAR.exe` is required only when processing RAR archives. ZIP extraction is built in.

## Configuration

Copy the example configuration and update its paths for your system:

```powershell
Copy-Item config.example.json config.json
```

Example `config.json`:

```json
{
  "unrar_tool": "C:\\Program Files\\WinRAR\\UnRAR.exe",
  "search_dirs": [
    "D:\\SteamLibrary\\steamapps\\common\\Sven Co-op\\svencoop_addon\\models\\player",
    "D:\\SteamLibrary\\steamapps\\common\\Sven Co-op\\svencoop_downloads\\models\\player"
  ],
  "install_dir": "D:\\SteamLibrary\\steamapps\\common\\Sven Co-op\\svencoop_addon\\models\\player",
  "temp_dir": "temp",
  "log_dir": "D:\\SteamLibrary\\steamapps\\common\\Sven Co-op",
  "scan_timeout": 10
}
```

| Setting | Description |
|---|---|
| `unrar_tool` | Full path to `UnRAR.exe`. ZIP archives do not require it. |
| `search_dirs` | Directories checked for existing model folders before installation. |
| `install_dir` | Destination directory for player model folders. |
| `temp_dir` | Temporary download and extraction directory. It is removed after processing each model. |
| `log_dir` | Directory containing the game's `console-*.log` files. |
| `scan_timeout` | Seconds to wait after the latest detected model before processing the collected models. |

Use escaped backslashes (`\\`) in Windows paths in JSON strings.

## Run

Run from the project directory:

```powershell
cargo run
```

To build and run a release executable:

```powershell
cargo build --release
.\target\release\uhs-model-downloader.exe
```

The application loads the model databases, then watches the most recently modified `console-*.log` file in `log_dir`. Run it from the directory containing `config.json`: the configuration file, `models.db`, and relative temporary-directory paths are resolved from the current working directory.

## In-Game Usage

This workflow has been tested on the UHS server, which uses a plugin to provide the model information the downloader needs. It is not guaranteed to work on other Sven Co-op servers: they may not have the same plugin or produce the expected log entries.

On UHS, with the downloader running, players should open the Sven Co-op console and enter:

```text
.model @all
```

The UHS server plugin responds by writing player model details to the game log. The downloader detects entries matching the format above and processes those models.

## How It Works

1. Watches the latest console log and collects model names from matching log lines.
2. Waits for `scan_timeout` seconds after the last new model is detected.
3. Looks up each model's MD5 in the downloaded GitHub database, with WootData as a fallback.
4. Resolves the model's source and currently processes GameBanana (`gb:`) sources.
5. Downloads and extracts the archive, then searches it for folders containing `.mdl` files.
6. Copies folders that are not already installed and records the results in SQLite.

## Local Database

The program creates `models.db` on startup, with the following tables:

- `requested_models` tracks processed model names and their status, such as `installed`, `not_found`, `no_source`, or `trashed`.
- `installed_folders` tracks folder names that have been installed or found in the configured search directories.

The database file is excluded from Git by `.gitignore`.

## Status Messages

- `[INSTALLED]` — the model folder was copied to the installation directory.
- `[SKIP]` — the model was already processed, or the folder already exists.
- `[NOT FOUND]` — no matching model was found in the available databases.
- `[NO SOURCE]` — no download source was found for the model.
- `[TRASHED]` — the GameBanana item has no available files.
- `[NO MDL FOUND]` — the downloaded archive contained no model folder with an `.mdl` file.
- `[ERROR]` — an error occurred while processing the model.

## Development

Check and test the Rust project with:

```powershell
cargo check
cargo test
```

## Notes

- Make sure `log_dir` exists and contains a `console-*.log` file before starting the application.
- Processed model statuses are stored in `models.db`. To retry a model that was marked as unavailable or failed, remove its record from `requested_models`.
- If RAR extraction fails, verify that `unrar_tool` points to a valid `UnRAR.exe`.
