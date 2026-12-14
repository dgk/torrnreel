use eframe::egui;
use std::sync::Arc;
use torrnreel::app::TorrNReelApp;
use torrnreel::project_store::ProjectStore;
use torrnreel::torrent_engine::TorrentEngine;
use tracing_subscriber::EnvFilter;

fn main() -> anyhow::Result<()> {
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,librqbit=warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .try_init();

    torrnreel::init_media()?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let rt_handle = rt.handle().clone();

    let store = Arc::new(ProjectStore::new()?);
    match store.load_library() {
        Ok(entries) => {
            for entry in &entries {
                match store.cleanup_orphaned_tmp_segments(&entry.info_hash) {
                    Ok(removed) if removed > 0 => {
                        tracing::info!(
                            info_hash = %entry.info_hash,
                            removed,
                            "cleaned orphaned temporary segment files"
                        );
                    }
                    Err(err) => {
                        tracing::warn!(
                            info_hash = %entry.info_hash,
                            "failed cleaning orphaned temporary segments: {err}"
                        );
                    }
                    _ => {}
                }
            }
        }
        Err(err) => {
            tracing::warn!("failed to load library for startup cleanup: {err}");
        }
    }

    match store.cleanup_orphaned_tmp_clipboard_clips() {
        Ok(removed) if removed > 0 => {
            tracing::info!(removed, "cleaned orphaned temporary clipboard clip files");
        }
        Err(err) => {
            tracing::warn!("failed cleaning orphaned temporary clipboard clips: {err}");
        }
        _ => {}
    }

    let engine = Arc::new(rt.block_on(TorrentEngine::new(Arc::clone(&store)))?);
    let engine_for_shutdown = Arc::clone(&engine);

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([960.0, 600.0]),
        ..Default::default()
    };

    let run_res = eframe::run_native(
        "TorrNReel",
        native_options,
        Box::new(move |cc| {
            Ok(Box::new(TorrNReelApp::new(
                cc,
                rt_handle,
                store,
                engine,
            )))
        }),
    );

    rt.block_on(engine_for_shutdown.shutdown());

    run_res.map_err(|err| anyhow::anyhow!("eframe failed: {err}"))
}
