mod commands;
pub mod credentials;
pub mod docker;
mod env_commands;
pub mod knowledge;
mod remote;
pub mod run;
mod run_commands;
mod knowledge_commands;
pub mod settings;
pub mod team;
mod team_commands;
mod settings_commands;

use tauri::Manager;

use commands::AppState;
use credentials::CredentialStore;
use docker::ImagePolicy;

/// 데이터 폴더를 이 프로세스만 쓰도록 잠근다. 다른 창이 이미 잠갔으면 None.
/// 잠금 파일을 다른 프로세스가 열 수 없게 열어 두는 방식이라, 앱이 어떻게 꺼지든 잠금은 저절로 풀린다.
fn lock_data_dir(data_dir: &std::path::Path) -> Option<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    options.open(data_dir.join("app.lock")).ok()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            // Windows: %LOCALAPPDATA%\com.orchestrationeditor.app\ (OneDrive 동기화 대상 아님)
            // 시험할 때는 OE_DATA_DIR로 다른 데이터 폴더를 쓴다 (사용자의 실제 기록·실행 중인 팀과 섞이지 않게)
            let data_dir = std::env::var_os("OE_DATA_DIR").map(std::path::PathBuf::from).filter(|p| p.is_absolute()).map(Ok).unwrap_or_else(|| app.path().app_local_data_dir())?;
            std::fs::create_dir_all(&data_dir)?;
            // 같은 데이터 폴더로 앱을 두 개 띄우면 두 번째 창이 "앱이 다시 켜졌다"며 실행 중인 팀의 기록을 덮어쓰고,
            // 같은 팀을 한 번 더 돌릴 수도 있다. 그래서 하나만 뜨게 잠근다.
            let Some(lock) = lock_data_dir(&data_dir) else {
                use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
                app.dialog()
                    .message("OrchestrationEditor가 이미 켜져 있습니다. 실행 중인 팀의 기록을 보호하려고 창은 하나만 엽니다.")
                    .title("OrchestrationEditor")
                    .kind(MessageDialogKind::Warning)
                    .blocking_show();
                std::process::exit(0);
            };
            let credentials = CredentialStore::open(data_dir.join("credentials"))?;
            let remote = std::sync::Arc::new(remote::Remote::open(&data_dir));
            app.manage(AppState {
                _lock: lock,
                credentials,
                image_policy: ImagePolicy::default(),
                settings_path: settings::app::app_settings_path(&data_dir),
                data_dir,
                runs: Default::default(),
                teams: Default::default(),
            });
            // 모바일 접속 (기획서 21장): 켜 둔 상태였으면 서버를 다시 띄운다
            app.manage(remote.clone());
            remote::init(app.handle(), remote);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::docker_status,
            commands::docker_list_tasks,
            commands::docker_create_task,
            commands::docker_exec,
            commands::docker_stop_task,
            commands::docker_remove_task,
            commands::docker_task_stats,
            commands::credentials_list,
            commands::credentials_save,
            commands::credentials_delete,
            settings_commands::app_settings_get,
            settings_commands::app_settings_save,
            settings_commands::project_open,
            settings_commands::project_save,
            settings_commands::project_save_raw,
            settings_commands::project_render,
            settings_commands::project_parse,
            settings_commands::preflight_check,
            settings_commands::project_close,
            settings_commands::mcp_get,
            settings_commands::mcp_save,
            settings_commands::secrets_list,
            settings_commands::secret_save,
            settings_commands::secret_delete,
            env_commands::env_status,
            env_commands::env_prepare,
            env_commands::env_export,
            env_commands::env_import,
            env_commands::snapshot_location_get,
            env_commands::snapshot_location_set,
            team_commands::team_state,
            team_commands::team_start,
            team_commands::team_say,
            team_commands::team_stop,
            team_commands::team_setup_answer,
            team_commands::team_save_paste,
            team_commands::team_preview,
            team_commands::team_pc_check,
            team_commands::team_logs,
            team_commands::team_file_diff,
            team_commands::team_apply,
            team_commands::team_reset,
            team_commands::team_resume,
            team_commands::team_history,
            team_commands::team_history_get,
            team_commands::team_history_logs,
            team_commands::memory_get,
            team_commands::memory_save,
            team_commands::memory_clear_cache,
            run_commands::run_state,
            run_commands::run_plans,
            run_commands::run_make_plan,
            run_commands::run_load_plan,
            run_commands::run_start,
            run_commands::run_stop,
            run_commands::run_logs,
            run_commands::run_file_diff,
            run_commands::run_apply,
            run_commands::run_reset,
            knowledge_commands::kb_list,
            knowledge_commands::kb_get,
            knowledge_commands::kb_save,
            knowledge_commands::kb_delete,
            knowledge_commands::kb_import,
            remote::remote_status,
            remote::remote_set_enabled,
            remote::remote_pair_start,
            remote::remote_device_remove,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
