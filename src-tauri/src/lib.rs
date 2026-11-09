mod commands;
pub mod credentials;
pub mod docker;
mod env_commands;
pub mod knowledge;
pub mod run;
mod run_commands;
mod knowledge_commands;
pub mod settings;
mod settings_commands;

use tauri::Manager;

use commands::AppState;
use credentials::CredentialStore;
use docker::ImagePolicy;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            // Windows: %LOCALAPPDATA%\com.orchestrationeditor.app\ (OneDrive 동기화 대상 아님)
            let data_dir = app.path().app_local_data_dir()?;
            let credentials = CredentialStore::open(data_dir.join("credentials"))?;
            app.manage(AppState {
                credentials,
                image_policy: ImagePolicy::default(),
                settings_path: settings::app::app_settings_path(&data_dir),
                data_dir,
            });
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
            env_commands::env_status,
            env_commands::env_prepare,
            env_commands::env_export,
            env_commands::env_import,
            run_commands::run_plans,
            run_commands::run_plan,
            run_commands::run_task,
            run_commands::run_diff,
            run_commands::run_apply,
            run_commands::run_discard,
            knowledge_commands::kb_list,
            knowledge_commands::kb_get,
            knowledge_commands::kb_save,
            knowledge_commands::kb_delete,
            knowledge_commands::kb_import,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
