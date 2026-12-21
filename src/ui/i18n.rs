use crate::model::Language;

/// Strongly typed localization table covering all screens, panels, modals, and status strings.
#[derive(Debug, Clone, Copy)]
pub struct Strings {
    // Common & Chrome
    pub app_name: &'static str,
    pub settings_button: &'static str,
    pub back_to_library: &'static str,
    pub back_button: &'static str,
    pub cancel: &'static str,
    pub save: &'static str,
    pub close: &'static str,
    pub open: &'static str,
    pub clear: &'static str,
    pub reset_filter: &'static str,
    pub browse: &'static str,
    pub delete: &'static str,
    pub error_prefix: &'static str,
    pub dismiss: &'static str,
    pub none: &'static str,
    pub retry: &'static str,
    pub stop: &'static str,
    pub updating: &'static str,

    // Settings Modal
    pub settings_title: &'static str,
    pub settings_interface_section: &'static str,
    pub settings_language: &'static str,
    pub settings_language_en: &'static str,
    pub settings_language_ru: &'static str,
    pub settings_font: &'static str,
    pub settings_font_bundled: &'static str,
    pub settings_font_system: &'static str,
    pub settings_font_opendyslexic: &'static str,
    pub settings_storage_section: &'static str,
    pub settings_cache_dir_override: &'static str,
    pub settings_cache_dir_hint: &'static str,
    pub settings_export_dir_override: &'static str,
    pub settings_export_dir_hint: &'static str,
    pub settings_restart_note: &'static str,
    pub settings_chunks_section: &'static str,
    pub settings_chunk_before: &'static str,
    pub settings_chunk_after: &'static str,
    pub settings_expand_delta: &'static str,
    pub settings_cue_padding: &'static str,
    pub settings_subtitles_section: &'static str,
    pub settings_show_subtitles_in_player: &'static str,

    // LibraryView
    pub library_title: &'static str,
    pub magnet_uri_label: &'static str,
    pub magnet_uri_hint: &'static str,
    pub open_add_button: &'static str,
    pub browse_torrent_button: &'static str,
    pub drop_torrent_hint: &'static str,
    pub drop_torrent_invalid_error: &'static str,
    pub resolving_magnet: &'static str,
    pub library_search_hint: &'static str,
    pub library_sort_label: &'static str,
    pub sort_recent: &'static str,
    pub sort_name: &'static str,
    pub sort_cache_size: &'static str,
    pub sort_clips: &'static str,
    pub library_empty_title: &'static str,
    pub library_empty_body: &'static str,
    pub library_no_match_title: &'static str,
    pub library_no_match_body: &'static str,
    pub remove_button: &'static str,
    pub remove_modal_title: &'static str,
    pub remove_keep_cache_button: &'static str,
    pub tooltip_magnet_prefix: &'static str,
    pub tooltip_file_prefix: &'static str,
    pub tooltip_info_hash_prefix: &'static str,
    pub torrent_files_filter: &'static str,

    // FilesView
    pub no_torrent_open: &'static str,
    pub no_videos_found: &'static str,
    pub files_search_hint: &'static str,
    pub files_filter_all: &'static str,
    pub files_filter_cached: &'static str,
    pub files_filter_clipped: &'static str,
    pub files_no_match_title: &'static str,
    pub files_no_match_body: &'static str,
    pub not_probed: &'static str,
    pub full_100_badge: &'static str,
    pub on_demand: &'static str,
    pub starting: &'static str,
    pub download_full: &'static str,

    // PlayerView Top Bar, Viewport & Transport
    pub no_video_selected: &'static str,
    pub download_full_video: &'static str,
    pub probing_metadata: &'static str,
    pub no_segment_loaded: &'static str,
    pub play_label: &'static str,
    pub pause_label: &'static str,
    pub preview_clip_button: &'static str,
    pub loop_button: &'static str,
    pub go_in_button: &'static str,
    pub set_in_button: &'static str,
    pub set_out_button: &'static str,
    pub go_out_button: &'static str,
    pub volume_label: &'static str,
    pub audio_label: &'static str,
    pub track_prefix: &'static str,
    pub embedded_track_prefix: &'static str,
    pub duration_unavailable: &'static str,
    pub zoom_out_tooltip: &'static str,
    pub zoom_in_tooltip: &'static str,
    pub expand_forward_tooltip: &'static str,
    pub expand_backward_tooltip: &'static str,
    pub click_to_edit_timecode: &'static str,
    pub step_back_frame_tooltip: &'static str,
    pub step_forward_frame_tooltip: &'static str,

    // Timelines
    pub global_timeline_title: &'static str,
    pub global_timeline_hint: &'static str,
    pub local_timeline_title: &'static str,
    pub local_timeline_empty: &'static str,
    pub zoom_fit: &'static str,
    pub zoom_to_clip: &'static str,
    pub in_label: &'static str,
    pub out_label: &'static str,

    // Subtitles Panel
    pub subtitles_title: &'static str,
    pub subtitles_search_hint: &'static str,
    pub subtitles_follow: &'static str,
    pub checking_embedded_subtitles: &'static str,
    pub no_subtitles_found: &'static str,
    pub loading_subtitle_cues: &'static str,
    pub subtitle_file_empty: &'static str,
    pub no_matching_cues: &'static str,
    pub refresh_subtitles_segments: &'static str,
    pub older_segments_missing_subtitles: &'static str,
    pub refresh: &'static str,
    pub cue_set_in_tooltip: &'static str,
    pub cue_set_out_tooltip: &'static str,
    pub cue_use_as_clip_tooltip: &'static str,
    pub no_embedded_subtitles_yet: &'static str,
    pub cue_jump_tooltip: &'static str,
    pub cue_download_open_tooltip: &'static str,

    // Clips & Export Panel + Clipboard + Modals
    pub clips_export_title: &'static str,
    pub clip_title_label: &'static str,
    pub clip_title_hint: &'static str,
    pub save_markers: &'static str,
    pub export_mp4: &'static str,
    pub reexport_mp4: &'static str,
    pub copy_mp4: &'static str,
    pub new_clip: &'static str,
    pub open_folder: &'static str,
    pub saved_clips_title: &'static str,
    pub no_saved_clips: &'static str,
    pub jump: &'static str,
    pub reveal_file: &'static str,
    pub status_exported: &'static str,
    pub status_outdated: &'static str,
    pub status_copied: &'static str,
    pub status_file_missing: &'static str,
    pub status_markers: &'static str,
    pub copied_to_clipboard_toast: &'static str,
    pub delete_clip_modal_title: &'static str,
    pub delete_clip_confirm_button: &'static str,
    pub err_clip_end_before_start: &'static str,
    pub err_no_segment_covers_clip: &'static str,
    pub err_video_duration_not_probed: &'static str,
}

const EN: Strings = Strings {
    app_name: "TorrNReel",
    settings_button: "Settings",
    back_to_library: "← Library",
    back_button: "← Back",
    cancel: "Cancel",
    save: "Save",
    close: "Close",
    open: "Open",
    clear: "Clear",
    reset_filter: "Reset filter",
    browse: "Browse...",
    delete: "Delete",
    error_prefix: "Error",
    dismiss: "Dismiss",
    none: "None",
    retry: "Retry",
    stop: "Stop",
    updating: "Updating...",

    settings_title: "Settings",
    settings_interface_section: "Interface & Fonts",
    settings_language: "Language",
    settings_language_en: "English",
    settings_language_ru: "Русский",
    settings_font: "Font",
    settings_font_bundled: "Bundled (Inter + JetBrains Mono)",
    settings_font_system: "System OS",
    settings_font_opendyslexic: "OpenDyslexic",
    settings_storage_section: "Storage Folders",
    settings_cache_dir_override: "Cache directory override:",
    settings_cache_dir_hint: "Default app data directory",
    settings_export_dir_override: "Export directory override:",
    settings_export_dir_hint: "Default clips directory",
    settings_restart_note: "Restart the app to apply cache directory changes.",
    settings_chunks_section: "Chunk & Cue Windows",
    settings_chunk_before: "Initial chunk before target:",
    settings_chunk_after: "Initial chunk after target:",
    settings_expand_delta: "Expand segment delta:",
    settings_cue_padding: "Cue clip padding:",
    settings_subtitles_section: "Player Subtitles",
    settings_show_subtitles_in_player: "Show subtitles overlay in player",

    library_title: "Torrent Library",
    magnet_uri_label: "Magnet URI:",
    magnet_uri_hint: "magnet:?xt=urn:btih:...",
    open_add_button: "Open / Add",
    browse_torrent_button: "Browse .torrent",
    drop_torrent_hint: "Drop .torrent file here to open",
    drop_torrent_invalid_error: "Dropped files did not contain a .torrent file.",
    resolving_magnet: "Resolving magnet metadata...",
    library_search_hint: "Search torrents...",
    library_sort_label: "Sort:",
    sort_recent: "Recent",
    sort_name: "Name",
    sort_cache_size: "Cache size",
    sort_clips: "Clips",
    library_empty_title: "No torrents yet",
    library_empty_body: "Paste a magnet URI, browse a .torrent file, or drop a .torrent file anywhere here.",
    library_no_match_title: "No matching torrents",
    library_no_match_body: "Try a different search query or reset the filter.",
    remove_button: "Remove",
    remove_modal_title: "Remove Torrent",
    remove_keep_cache_button: "Remove from library",
    tooltip_magnet_prefix: "Magnet:",
    tooltip_file_prefix: "File:",
    tooltip_info_hash_prefix: "Info hash:",
    torrent_files_filter: "Torrent files",

    no_torrent_open: "No torrent is currently open.",
    no_videos_found: "No supported video files were found in this torrent.",
    files_search_hint: "Search video files...",
    files_filter_all: "All",
    files_filter_cached: "Cached",
    files_filter_clipped: "Clipped",
    files_no_match_title: "No matching video files",
    files_no_match_body: "Adjust your search query or filter.",
    not_probed: "Not probed",
    full_100_badge: "Full 100%",
    on_demand: "On-demand",
    starting: "Starting...",
    download_full: "Download Full",

    no_video_selected: "No video is currently selected.",
    download_full_video: "Download Full Video",
    probing_metadata: "Probing video metadata...",
    no_segment_loaded: "Click the Global Timeline or pick a subtitle cue to load a segment.",
    play_label: "Play",
    pause_label: "Pause",
    preview_clip_button: "Clip",
    loop_button: "Loop",
    go_in_button: "Go In",
    set_in_button: "Set In",
    set_out_button: "Set Out",
    go_out_button: "Go Out",
    volume_label: "Volume",
    audio_label: "Audio",
    track_prefix: "Track",
    embedded_track_prefix: "Embedded",
    duration_unavailable: "Duration unavailable — probe video metadata first",
    zoom_out_tooltip: "Zoom out",
    zoom_in_tooltip: "Zoom in",
    expand_forward_tooltip: "Expand active segment forward",
    expand_backward_tooltip: "Expand active segment backward",
    click_to_edit_timecode: "Click to edit timecode (HH:MM:SS.mmm)",
    step_back_frame_tooltip: "-1 frame",
    step_forward_frame_tooltip: "+1 frame",

    global_timeline_title: "Global Timeline",
    global_timeline_hint: "Click to jump/download • Drag to select a parallel range",
    local_timeline_title: "Local Timeline",
    local_timeline_empty: "Local Timeline: no segment open yet.",
    zoom_fit: "Fit",
    zoom_to_clip: "Zoom Clip",
    in_label: "In",
    out_label: "Out",

    subtitles_title: "Subtitles",
    subtitles_search_hint: "Search subtitles...",
    subtitles_follow: "Follow",
    checking_embedded_subtitles: "Checking for embedded subtitle tracks...",
    no_subtitles_found: "No external or embedded subtitles found.",
    loading_subtitle_cues: "Loading subtitle cues...",
    subtitle_file_empty: "Subtitle file contains no cues.",
    no_matching_cues: "No matching subtitle cues.",
    refresh_subtitles_segments: "Refresh Subtitles in Downloaded Segments",
    older_segments_missing_subtitles: "Some older segments lack subtitle streams.",
    refresh: "Refresh",
    cue_set_in_tooltip: "Set In from cue",
    cue_set_out_tooltip: "Set Out from cue",
    cue_use_as_clip_tooltip: "Use cue as In–Out clip",
    no_embedded_subtitles_yet: "No subtitles extracted yet. Download video segments or the full video to load embedded subtitles from downloaded blocks.",
    cue_jump_tooltip: "Click to jump to timestamp",
    cue_download_open_tooltip: "Click to download & open segment",

    clips_export_title: "Clips & Export",
    clip_title_label: "Title:",
    clip_title_hint: "Optional clip title",
    save_markers: "Save Markers",
    export_mp4: "Export MP4",
    reexport_mp4: "Re-export",
    copy_mp4: "Copy MP4",
    new_clip: "New Clip",
    open_folder: "Open Folder",
    saved_clips_title: "Saved Clips",
    no_saved_clips: "No saved clips yet. Set In / Out markers and save, export, or copy MP4.",
    jump: "Jump",
    reveal_file: "Reveal",
    status_exported: "Exported",
    status_outdated: "Outdated MP4",
    status_copied: "Copied",
    status_file_missing: "File missing",
    status_markers: "Markers",
    copied_to_clipboard_toast: "MP4 copied to clipboard",
    delete_clip_modal_title: "Delete Clip",
    delete_clip_confirm_button: "Delete Clip",
    err_clip_end_before_start: "Clip End must be greater than Clip Start.",
    err_no_segment_covers_clip: "No downloaded segment covers the full Start–End range. Expand or download the range first.",
    err_video_duration_not_probed: "Video duration is not probed yet. Wait for probing or click Retry.",
};

const RU: Strings = Strings {
    app_name: "TorrNReel",
    settings_button: "Настройки",
    back_to_library: "← Библиотека",
    back_button: "← Назад",
    cancel: "Отмена",
    save: "Сохранить",
    close: "Закрыть",
    open: "Открыть",
    clear: "Очистить",
    reset_filter: "Сбросить фильтр",
    browse: "Обзор...",
    delete: "Удалить",
    error_prefix: "Ошибка",
    dismiss: "Скрыть",
    none: "Нет",
    retry: "Повторить",
    stop: "Стоп",
    updating: "Обновление...",

    settings_title: "Настройки",
    settings_interface_section: "Интерфейс и шрифты",
    settings_language: "Язык",
    settings_language_en: "English",
    settings_language_ru: "Русский",
    settings_font: "Шрифт",
    settings_font_bundled: "Встроенный (Inter + JetBrains Mono)",
    settings_font_system: "Системный (ОС)",
    settings_font_opendyslexic: "OpenDyslexic",
    settings_storage_section: "Папки хранения",
    settings_cache_dir_override: "Папка кэша торрентов:",
    settings_cache_dir_hint: "Папка данных по умолчанию",
    settings_export_dir_override: "Папка экспорта клипов:",
    settings_export_dir_hint: "Папка клипов по умолчанию",
    settings_restart_note: "Перезапустите приложение, чтобы применить изменение папки кэша.",
    settings_chunks_section: "Окна загрузки и субтитров",
    settings_chunk_before: "Запас до целевой позиции:",
    settings_chunk_after: "Запас после целевой позиции:",
    settings_expand_delta: "Шаг расширения сегмента:",
    settings_cue_padding: "Отступ клипа по субтитру:",
    settings_subtitles_section: "Субтитры в плеере",
    settings_show_subtitles_in_player: "Показывать субтитры поверх видео",

    library_title: "Библиотека торрентов",
    magnet_uri_label: "Magnet-ссылка:",
    magnet_uri_hint: "magnet:?xt=urn:btih:...",
    open_add_button: "Открыть / Добавить",
    browse_torrent_button: "Выбрать .torrent",
    drop_torrent_hint: "Перетащите .torrent-файл сюда",
    drop_torrent_invalid_error: "Перетащенные файлы не содержат .torrent-файл.",
    resolving_magnet: "Получение метаданных magnet-ссылки...",
    library_search_hint: "Поиск торрентов...",
    library_sort_label: "Сортировка:",
    sort_recent: "Недавние",
    sort_name: "По имени",
    sort_cache_size: "По размеру кэша",
    sort_clips: "По клипам",
    library_empty_title: "Библиотека пуста",
    library_empty_body: "Вставьте magnet-ссылку, выберите .torrent-файл или перетащите его в окно.",
    library_no_match_title: "Ничего не найдено",
    library_no_match_body: "Попробуйте изменить запрос или сбросить фильтр.",
    remove_button: "Удалить",
    remove_modal_title: "Удалить торрент",
    remove_keep_cache_button: "Удалить из библиотеки",
    tooltip_magnet_prefix: "Magnet-ссылка:",
    tooltip_file_prefix: "Файл:",
    tooltip_info_hash_prefix: "Инфо-хеш:",
    torrent_files_filter: "Торрент-файлы",

    no_torrent_open: "Торрент сейчас не открыт.",
    no_videos_found: "В этом торренте не найдено поддерживаемых видеофайлов.",
    files_search_hint: "Поиск видеофайлов...",
    files_filter_all: "Все",
    files_filter_cached: "В кэше",
    files_filter_clipped: "С клипами",
    files_no_match_title: "Видеофайлы не найдены",
    files_no_match_body: "Измените поисковый запрос или фильтр.",
    not_probed: "Не проверено",
    full_100_badge: "Полностью 100%",
    on_demand: "По запросу",
    starting: "Запуск...",
    download_full: "Скачать полностью",

    no_video_selected: "Видео не выбрано.",
    download_full_video: "Скачать видео полностью",
    probing_metadata: "Анализ метаданных видео...",
    no_segment_loaded: "Нажмите на общую шкалу или выберите субтитр, чтобы загрузить сегмент.",
    play_label: "Пуск",
    pause_label: "Пауза",
    preview_clip_button: "Клип",
    loop_button: "Повтор",
    go_in_button: "К началу",
    set_in_button: "Начало",
    set_out_button: "Конец",
    go_out_button: "К концу",
    volume_label: "Громкость",
    audio_label: "Аудио",
    track_prefix: "Дорожка",
    embedded_track_prefix: "Встроенная",
    duration_unavailable: "Длительность недоступна — сначала выполните анализ метаданных",
    zoom_out_tooltip: "Уменьшить масштаб",
    zoom_in_tooltip: "Увеличить масштаб",
    expand_forward_tooltip: "Расширить активный сегмент вперёд",
    expand_backward_tooltip: "Расширить активный сегмент назад",
    click_to_edit_timecode: "Нажмите, чтобы ввести таймкод (ЧЧ:ММ:СС.ммм)",
    step_back_frame_tooltip: "-1 кадр",
    step_forward_frame_tooltip: "+1 кадр",

    global_timeline_title: "Общая шкала",
    global_timeline_hint: "Клик — переход/загрузка • Перетаскивание — диапазон",
    local_timeline_title: "Локальная шкала",
    local_timeline_empty: "Локальная шкала: сегмент ещё не открыт.",
    zoom_fit: "Всё",
    zoom_to_clip: "К клипу",
    in_label: "Начало",
    out_label: "Конец",

    subtitles_title: "Субтитры",
    subtitles_search_hint: "Поиск по субтитрам...",
    subtitles_follow: "Следовать",
    checking_embedded_subtitles: "Поиск встроенных дорожек субтитров...",
    no_subtitles_found: "Внешние и встроенные субтитры не найдены.",
    loading_subtitle_cues: "Загрузка субтитров...",
    subtitle_file_empty: "Файл субтитров не содержит реплик.",
    no_matching_cues: "Подходящих реплик не найдено.",
    refresh_subtitles_segments: "Обновить субтитры в загруженных сегментах",
    older_segments_missing_subtitles: "В некоторых старых сегментах нет дорожек субтитров.",
    refresh: "Обновить",
    cue_set_in_tooltip: "Задать начало по субтитру",
    cue_set_out_tooltip: "Задать конец по субтитру",
    cue_use_as_clip_tooltip: "Использовать субтитр как клип",
    no_embedded_subtitles_yet: "Субтитры ещё не извлечены. Загрузите сегменты видео или всё видео, чтобы прочитать встроенные субтитры из загруженных блоков.",
    cue_jump_tooltip: "Нажмите, чтобы перейти к отметке времени",
    cue_download_open_tooltip: "Нажмите, чтобы загрузить и открыть сегмент",

    clips_export_title: "Клипы и экспорт",
    clip_title_label: "Название:",
    clip_title_hint: "Название клипа (необязательно)",
    save_markers: "Сохранить метки",
    export_mp4: "Экспорт MP4",
    reexport_mp4: "Переэкспорт",
    copy_mp4: "Копировать MP4",
    new_clip: "Новый клип",
    open_folder: "Открыть папку",
    saved_clips_title: "Сохранённые клипы",
    no_saved_clips: "Клипов пока нет. Задайте метки начала/конца и сохраните, экспортируйте или скопируйте MP4.",
    jump: "Перейти",
    reveal_file: "Показать",
    status_exported: "Экспортирован",
    status_outdated: "Устарел MP4",
    status_copied: "Скопирован",
    status_file_missing: "Файл отсутствует",
    status_markers: "Метки",
    copied_to_clipboard_toast: "MP4 скопирован в буфер обмена",
    delete_clip_modal_title: "Удалить клип",
    delete_clip_confirm_button: "Удалить клип",
    err_clip_end_before_start: "Конец клипа должен быть больше начала.",
    err_no_segment_covers_clip: "Ни один загруженный сегмент не покрывает весь диапазон Начало–Конец. Сначала расширьте или загрузите диапазон.",
    err_video_duration_not_probed: "Длительность видео ещё не определена. Дождитесь анализа или нажмите «Повторить».",
};

/// Returns the static localization table for `lang`.
pub fn tr(lang: Language) -> &'static Strings {
    match lang {
        Language::En => &EN,
        Language::Ru => &RU,
    }
}

/// Formats the current clips export folder path label.
pub fn current_clips_folder(lang: Language, path: &str) -> String {
    match lang {
        Language::En => format!("Current clips export folder: {path}"),
        Language::Ru => format!("Текущая папка экспорта клипов: {path}"),
    }
}

/// Formats the current torrent cache folder path label.
pub fn current_cache_folder(lang: Language, path: &str) -> String {
    match lang {
        Language::En => format!("Current torrent cache folder: {path}"),
        Language::Ru => format!("Текущая папка кэша торрентов: {path}"),
    }
}

/// Formats the confirmation prompt body for removing a torrent from the library.
pub fn remove_torrent_body(lang: Language, name: &str, cache_size: &str) -> String {
    match lang {
        Language::En => format!(
            "Remove \"{name}\" from the library? Disk cache currently uses {cache_size}."
        ),
        Language::Ru => format!(
            "Удалить «{name}» из библиотеки? Кэш на диске сейчас занимает {cache_size}."
        ),
    }
}

/// Formats the destructive button label for removing a torrent and deleting its disk cache.
pub fn remove_cache_button(lang: Language, size_str: &str) -> String {
    match lang {
        Language::En => format!("Remove & Delete Cache ({size_str})"),
        Language::Ru => format!("Удалить с кэшем ({size_str})"),
    }
}

/// Formats the peer count and download speed pill.
pub fn peers_speed(lang: Language, peers: usize, mbps: f64) -> String {
    match lang {
        Language::En => format!("Peers: {peers} • {mbps:.2} MB/s"),
        Language::Ru => format!("Пиры: {peers} • {mbps:.2} МБ/с"),
    }
}

/// Formats the video and subtitle file count summary.
pub fn videos_subtitles_summary(lang: Language, videos: usize, subtitles: usize) -> String {
    match lang {
        Language::En => format!("{videos} videos • {subtitles} subtitles"),
        Language::Ru => format!("Видео: {videos} • Субтитры: {subtitles}"),
    }
}

/// Formats a video count badge.
pub fn videos_count(lang: Language, count: usize) -> String {
    match lang {
        Language::En => format!("{count} videos"),
        Language::Ru => format!("Видео: {count}"),
    }
}

/// Formats a disk cache size badge.
pub fn cache_size_badge(lang: Language, size_str: &str) -> String {
    match lang {
        Language::En => format!("{size_str} cache"),
        Language::Ru => format!("Кэш: {size_str}"),
    }
}

/// Formats a clips count badge.
pub fn clips_count(lang: Language, count: usize) -> String {
    match lang {
        Language::En => format!("{count} clips"),
        Language::Ru => format!("Клипы: {count}"),
    }
}

/// Formats a segments count badge.
pub fn segments_count(lang: Language, count: usize) -> String {
    match lang {
        Language::En => format!("{count} segments"),
        Language::Ru => format!("Сегменты: {count}"),
    }
}

/// Formats the `All (N)` quick filter label in `FilesView`.
pub fn filter_all_count(lang: Language, count: usize) -> String {
    format!("{} ({count})", tr(lang).files_filter_all)
}

/// Formats the `Cached (N)` quick filter label in `FilesView`.
pub fn filter_cached_count(lang: Language, count: usize) -> String {
    format!("{} ({count})", tr(lang).files_filter_cached)
}

/// Formats the `Clipped (N)` quick filter label in `FilesView`.
pub fn filter_clipped_count(lang: Language, count: usize) -> String {
    format!("{} ({count})", tr(lang).files_filter_clipped)
}

/// Formats the active chunk downloads popover trigger label.
pub fn active_chunks_button(lang: Language, count: usize) -> String {
    match lang {
        Language::En => format!("⬇ {count} chunks ▾"),
        Language::Ru => format!("⬇ Загрузки: {count} ▾"),
    }
}

/// Formats the contextual external subtitle download button label.
pub fn download_selected(lang: Language, count: usize) -> String {
    match lang {
        Language::En => format!("Download Selected ({count})"),
        Language::Ru => format!("Скачать выбранные ({count})"),
    }
}

/// Formats the MP4 export progress bar label.
pub fn exporting_progress(lang: Language, pct: f32) -> String {
    match lang {
        Language::En => format!("Exporting MP4: {pct:.0}%"),
        Language::Ru => format!("Экспорт MP4: {pct:.0}%"),
    }
}

/// Formats the clipboard MP4 render progress bar label.
pub fn preparing_clipboard_progress(lang: Language, pct: f32) -> String {
    match lang {
        Language::En => format!("Preparing clipboard MP4: {pct:.0}%"),
        Language::Ru => format!("Подготовка MP4 для буфера: {pct:.0}%"),
    }
}

/// Formats the clip duration badge below the local trim track.
pub fn clip_duration_badge(lang: Language, secs: f64) -> String {
    match lang {
        Language::En => format!("Clip: {secs:.2} s"),
        Language::Ru => format!("Клип: {secs:.2} с"),
    }
}

/// Formats the confirmation prompt body for deleting a saved clip.
pub fn delete_clip_body(lang: Language, title: &str) -> String {
    match lang {
        Language::En => format!("Delete clip \"{title}\"?"),
        Language::Ru => format!("Удалить клип «{title}»?"),
    }
}

/// Formats the status message when opening a torrent file or library entry.
pub fn opening_target(lang: Language, target: &str) -> String {
    match lang {
        Language::En => format!("Opening {target}..."),
        Language::Ru => format!("Открытие {target}..."),
    }
}

/// Formats a numbered embedded subtitle track fallback label.
pub fn embedded_track_numbered(lang: Language, one_based: usize) -> String {
    format!("{} #{one_based}", tr(lang).embedded_track_prefix)
}

/// Formats the forward segment expansion button label (`+Ns →`).
pub fn expand_forward_button(lang: Language, secs: u64) -> String {
    match lang {
        Language::En => format!("+{secs}s →"),
        Language::Ru => format!("+{secs}с →"),
    }
}

/// Formats the backward segment expansion button label (`← -Ns`).
pub fn expand_backward_button(lang: Language, secs: u64) -> String {
    match lang {
        Language::En => format!("← -{secs}s"),
        Language::Ru => format!("← -{secs}с"),
    }
}

/// Formats the segment expansion task label (`Expand +Ns` / `Expand -Ns`).
pub fn expand_task_label(lang: Language, signed_secs: i64) -> String {
    match lang {
        Language::En => format!("Expand {signed_secs:+}s"),
        Language::Ru => format!("Расширение {signed_secs:+}с"),
    }
}

/// Formats the warning shown when clip markers touch the edge of a partial segment.
pub fn expand_segment_bounds_hint(lang: Language, secs: u64) -> String {
    match lang {
        Language::En => format!("Expand segment with -{secs}s / +{secs}s to widen bounds"),
        Language::Ru => {
            format!("Расширьте сегмент кнопками -{secs}с / +{secs}с, чтобы раздвинуть границы")
        }
    }
}

/// Formats the hover tooltip for the `×` cancel badge on an active chunk download.
pub fn click_x_stop_download(lang: Language, label: &str) -> String {
    match lang {
        Language::En => format!("Click × to stop download ({label})"),
        Language::Ru => format!("Нажмите ×, чтобы остановить загрузку ({label})"),
    }
}

/// Formats the hover tooltip for a saved clip marker on the global timeline.
pub fn timeline_clip_tooltip(lang: Language, title: &str, start: &str, end: &str) -> String {
    match lang {
        Language::En => format!("Clip: {title} ({start} – {end}) — click to open"),
        Language::Ru => format!("Клип: {title} ({start} – {end}) — нажмите, чтобы открыть"),
    }
}

/// Formats the hover tooltip for an active downloading chunk on the global timeline.
pub fn downloading_chunk_tooltip(lang: Language, label: &str, pct_suffix: &str) -> String {
    match lang {
        Language::En => format!("Downloading {label}{pct_suffix} — click × or right-click to stop"),
        Language::Ru => {
            format!("Загрузка {label}{pct_suffix} — нажмите × или ПКМ для остановки")
        }
    }
}

/// Formats the drag-selection range tooltip on the global timeline.
pub fn select_range_tooltip(lang: Language, start: &str, end: &str, secs: f64) -> String {
    match lang {
        Language::En => format!("Select range: {start} – {end} ({secs:.1} s)"),
        Language::Ru => format!("Выбор диапазона: {start} – {end} ({secs:.1} с)"),
    }
}

/// Formats the context menu action for cancelling an active chunk download.
pub fn stop_download_label(lang: Language, label: &str) -> String {
    match lang {
        Language::En => format!("Stop download ({label})"),
        Language::Ru => format!("Остановить загрузку ({label})"),
    }
}

/// Formats an error banner for permanent MP4 clip export failure.
pub fn clip_export_failed(lang: Language, err: &str) -> String {
    match lang {
        Language::En => format!("Clip export failed: {err}"),
        Language::Ru => format!("Ошибка экспорта клипа: {err}"),
    }
}

/// Formats an error banner for clipboard MP4 render failure.
pub fn clipboard_export_failed(lang: Language, err: &str) -> String {
    match lang {
        Language::En => format!("Clipboard clip export failed: {err}"),
        Language::Ru => format!("Ошибка подготовки клипа для буфера: {err}"),
    }
}

/// Formats an error banner for OS clipboard write failure.
pub fn clipboard_copy_failed(lang: Language, err: &str) -> String {
    match lang {
        Language::En => format!("Failed to copy clip to clipboard: {err}"),
        Language::Ru => format!("Не удалось скопировать клип в буфер обмена: {err}"),
    }
}

/// Formats an error banner when saving settings fails.
pub fn save_settings_failed(lang: Language, err: &str) -> String {
    match lang {
        Language::En => format!("Failed to save settings: {err}"),
        Language::Ru => format!("Не удалось сохранить настройки: {err}"),
    }
}

/// Formats an error banner when starting a chunk download fails.
pub fn start_chunk_failed(lang: Language, err: &str) -> String {
    match lang {
        Language::En => format!("Failed to start chunk download: {err}"),
        Language::Ru => format!("Не удалось запустить загрузку фрагмента: {err}"),
    }
}

/// Formats an error banner when opening the clips export folder fails.
pub fn open_folder_failed(lang: Language, err: &str) -> String {
    match lang {
        Language::En => format!("Failed to open export folder: {err}"),
        Language::Ru => format!("Не удалось открыть папку экспорта: {err}"),
    }
}

/// Formats an error banner when revealing an exported MP4 file fails.
pub fn reveal_file_failed(lang: Language, err: &str) -> String {
    match lang {
        Language::En => format!("Failed to reveal file: {err}"),
        Language::Ru => format!("Не удалось показать файл: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Language;

    #[test]
    fn en_and_ru_strings_are_non_empty_and_distinct() {
        let en = tr(Language::En);
        let ru = tr(Language::Ru);
        assert!(!en.library_title.is_empty());
        assert!(!ru.library_title.is_empty());
        assert_ne!(en.settings_title, ru.settings_title);
        assert_eq!(en.files_filter_clipped, "Clipped");
        assert!(!ru.files_filter_clipped.is_empty());
        assert!(!en.copy_mp4.is_empty());
        assert!(!ru.copy_mp4.is_empty());

        // Verify parameterized formatters produce distinct localized text
        assert_ne!(
            remove_cache_button(Language::En, "12 MB"),
            remove_cache_button(Language::Ru, "12 MB")
        );
        assert!(download_selected(Language::En, 3).contains('3'));
        assert!(download_selected(Language::Ru, 3).contains('3'));

        assert!(!en.tooltip_magnet_prefix.is_empty());
        assert!(!ru.tooltip_magnet_prefix.is_empty());
        assert_ne!(en.tooltip_info_hash_prefix, ru.tooltip_info_hash_prefix);
        assert_ne!(en.embedded_track_prefix, ru.embedded_track_prefix);
        assert_ne!(en.track_prefix, ru.track_prefix);
        assert_ne!(en.duration_unavailable, ru.duration_unavailable);
        assert_ne!(en.zoom_out_tooltip, ru.zoom_out_tooltip);
        assert_ne!(en.zoom_in_tooltip, ru.zoom_in_tooltip);
        assert_ne!(en.click_to_edit_timecode, ru.click_to_edit_timecode);
        assert_ne!(en.step_back_frame_tooltip, ru.step_back_frame_tooltip);
        assert_ne!(en.step_forward_frame_tooltip, ru.step_forward_frame_tooltip);
        assert_ne!(en.no_embedded_subtitles_yet, ru.no_embedded_subtitles_yet);
        assert_ne!(en.err_clip_end_before_start, ru.err_clip_end_before_start);
        assert_ne!(en.err_no_segment_covers_clip, ru.err_no_segment_covers_clip);

        assert_ne!(
            opening_target(Language::En, "movie.torrent"),
            opening_target(Language::Ru, "movie.torrent")
        );
        assert!(expand_segment_bounds_hint(Language::En, 45).contains("-45s / +45s"));
        assert!(expand_segment_bounds_hint(Language::Ru, 45).contains("-45с / +45с"));
        assert_ne!(
            clip_export_failed(Language::En, "io"),
            clip_export_failed(Language::Ru, "io")
        );
        assert_ne!(
            clipboard_copy_failed(Language::En, "io"),
            clipboard_copy_failed(Language::Ru, "io")
        );
        assert_ne!(
            open_folder_failed(Language::En, "io"),
            open_folder_failed(Language::Ru, "io")
        );
        assert_ne!(
            reveal_file_failed(Language::En, "io"),
            reveal_file_failed(Language::Ru, "io")
        );
    }
}
