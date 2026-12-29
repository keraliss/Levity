use tauri_plugin_dialog::DialogExt;

#[tauri::command]
pub async fn export_usage(window: tauri::WebviewWindow, csv: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(file) = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Export usage")
            .add_filter("CSV", &["csv"])
            .set_file_name("levity-usage.csv")
            .blocking_save_file()
        else {
            return Ok(false);
        };
        let path = file.into_path().map_err(|e| e.to_string())?;
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("csv"))
        {
            return Err("Choose a .csv file".to_string());
        }
        std::fs::write(path, csv).map_err(|e| e.to_string())?;
        Ok(true)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(target_os = "macos")]
#[tauri::command]
pub fn usage_menu(
    app: tauri::AppHandle,
    title: Option<String>,
    lines: Vec<String>,
) -> tauri::Result<()> {
    use tauri::{
        menu::{MenuBuilder, MenuItem},
        tray::TrayIconBuilder,
    };
    const ID: &str = "levity-usage";
    let Some(title) = title else {
        app.remove_tray_by_id(ID);
        return Ok(());
    };
    let mut builder = MenuBuilder::new(&app);
    for line in lines {
        builder = builder.item(&MenuItem::new(&app, line, false, None::<&str>)?);
    }
    let menu = builder
        .separator()
        .text("show-usage", "Open Levity Usage")
        .build()?;
    if let Some(tray) = app.tray_by_id(ID) {
        tray.set_title(Some(title))?;
        tray.set_menu(Some(menu))?;
    } else {
        TrayIconBuilder::with_id(ID)
            .title(title)
            .menu(&menu)
            .build(&app)?;
    }
    Ok(())
}

pub fn show_usage(app: &tauri::AppHandle) {
    use tauri::{Emitter, Manager};
    if let Some(window) = app
        .get_webview_window("main")
        .or_else(|| app.webview_windows().into_values().next())
    {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        let _ = window.emit("show-usage", ());
    }
}
