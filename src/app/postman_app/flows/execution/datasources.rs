//! Session-only host configuration. Resolving a profile never connects to a database.
use super::*;
use gpui_kit::component::notification::Notification;
use postman_flow::{multi::DatasourceProfiles, protocol::HttpInspector, sql::SqlRuntime};
use std::{io::Read, path::Path};

pub(in super::super) struct Configuration {
    pub runtime: SqlRuntime,
    pub inspector: HttpInspector,
}
fn load(path: &Path) -> Result<Configuration, &'static str> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct File {
        datasources: DatasourceProfiles,
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(2 * 1024 * 1024 + 1).read_to_end(&mut bytes))
        .map_err(|_| "Cannot read datasource configuration.")?;
    if bytes.len() > 2 * 1024 * 1024 {
        return Err("Datasource configuration exceeds 2 MiB.");
    }
    let file: File = yaml_serde::from_slice(&bytes)
        .map_err(|_| "Invalid datasource configuration. Expected a datasources mapping.")?;
    let mut inspector = HttpInspector::default();
    let config = file
        .datasources
        .resolve(path.parent().unwrap_or_else(|| Path::new(".")), |s| {
            inspector.protect(s)
        })
        .map_err(|_| {
            "Cannot resolve datasource profiles. Check dialect, path, URL or environment variable."
        })?;
    Ok(Configuration {
        runtime: config.runtime(),
        inspector,
    })
}
impl FlowsView {
    pub(in super::super) fn load_datasources(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx)
            || self.execution.loading_datasources
            || self.file_operation_pending()
        {
            return;
        }
        self.execution.loading_datasources = true;
        let selection = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Load datasource configuration YAML".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = match selection.await {
                Ok(Ok(Some(paths))) if !paths.is_empty() => {
                    let path = paths[0].clone();
                    Some(cx.background_executor().spawn(async move { load(&path) }).await)
                }
                Ok(Ok(_)) => None,
                _ => Some(Err("Could not open the datasource picker.")),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.execution.loading_datasources = false;
                if let Some(result) = result {
                    let message = match result {
                        Ok(config) => {
                            let count = config.runtime.catalog().profiles.len();
                            this.execution.datasources = Some(config);
                            format!("Loaded {count} datasource profiles for this session. Applies to future runs.")
                        }
                        Err(error) => error.into(),
                    };
                    window.push_notification(Notification::info(message), cx);
                }
                cx.notify();
            });
        }).detach();
        cx.notify();
    }
}
