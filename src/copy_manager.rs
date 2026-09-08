use gtk::glib;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use tracing::debug;
use crate::errors::{FmError, FmResult, IoContext};
use crate::progress_dialog::{ProgressReporter, MultiFileProgressReporter};

const BUFFER_SIZE: usize = 1024 * 1024; // 1MB буфер для чтения

/// Функция копирования одного файла: источник, цель, переиспользуемый буфер.
type CopyFileFn<'a> = dyn Fn(&Path, &Path, &mut [u8]) -> FmResult<()> + 'a;

/// Режим обработки символических ссылок при копировании.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub enum SymlinkMode {
    /// Воссоздать симлинк с тем же target path.
    #[default]
    Preserve,
    /// Пропустить симлинки.
    Skip,
    /// Файлы — копировать содержимое по ссылке, директории — пропустить.
    FollowFiles,
}

pub struct CopyManager {
    progress_reporter: ProgressReporter,
}

// === Общий цикл копирования файла ===

/// Копирует один файл побайтово с проверкой отмены и отчётом прогресса.
/// `is_cancelled` — проверка флага отмены.
/// `on_bytes_copied` — вызывается после записи каждого блока.
/// `total_copied` — текущее суммарное количество скопированных байт (для throttling).
fn copy_file_buffered(
    source_path: &Path,
    target_path: &Path,
    buffer: &mut [u8],
    is_cancelled: impl Fn() -> bool,
    on_bytes_copied: impl Fn(u64),
    total_copied: impl Fn() -> u64,
) -> FmResult<()> {
    // Цель открывается с усечением, поэтому копирование файла в себя обнулило
    // бы его ещё до чтения. Сравниваем объекты, а не пути: коллизию даёт и
    // симлинк, и жёсткая ссылка.
    if crate::utils::is_same_file(source_path, target_path) {
        return Err(FmError::SameFile(source_path.to_path_buf()));
    }

    let mut reader = File::open(source_path)
        .io_ctx(|| format!("Открытие {}", source_path.display()))?;

    let mut writer = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(target_path)
        .io_ctx(|| format!("Создание {}", target_path.display()))?;

    loop {
        if is_cancelled() {
            return Err(FmError::Cancelled);
        }

        let bytes_read = reader.read(buffer)
            .io_ctx(|| format!("Чтение {}", source_path.display()))?;
        if bytes_read == 0 {
            break;
        }

        writer.write_all(&buffer[..bytes_read])
            .io_ctx(|| format!("Запись {}", target_path.display()))?;
        on_bytes_copied(bytes_read as u64);

        // Небольшая пауза чтобы не нагружать систему
        if total_copied().is_multiple_of(BUFFER_SIZE as u64 * 5) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    writer.flush()
        .io_ctx(|| format!("Сброс буфера {}", target_path.display()))?;
    Ok(())
}

// === Общий обход директории ===

/// Рекурсивно копирует содержимое директории.
/// `copy_single_file` — функция копирования одного файла.
/// `is_cancelled` — проверка флага отмены.
/// `symlink_mode` — режим обработки символических ссылок.
fn copy_directory_contents_recursive(
    source_path: &Path,
    target_path: &Path,
    buffer: &mut [u8],
    copy_single_file: &CopyFileFn<'_>,
    is_cancelled: &dyn Fn() -> bool,
    symlink_mode: SymlinkMode,
) -> FmResult<()> {
    let entries = std::fs::read_dir(source_path)
        .io_ctx(|| format!("Чтение директории {}", source_path.display()))?;

    for entry in entries {
        let entry = entry
            .io_ctx(|| format!("Элемент в {}", source_path.display()))?;
        let entry_path = entry.path();
        let entry_name = entry.file_name();
        let target_entry_path = target_path.join(entry_name);

        if is_cancelled() {
            return Err(FmError::Cancelled);
        }

        // Обработка символических ссылок
        if entry_path.is_symlink() {
            match symlink_mode {
                SymlinkMode::Preserve => {
                    let link_target = std::fs::read_link(&entry_path)
                        .io_ctx(|| format!("Чтение симлинка {}", entry_path.display()))?;
                    #[cfg(unix)]
                    std::os::unix::fs::symlink(&link_target, &target_entry_path)
                        .io_ctx(|| format!("Создание симлинка {}", target_entry_path.display()))?;
                    #[cfg(not(unix))]
                    {
                        warn!(path = %entry_path.display(), "Пропуск симлинка на не-Unix платформе");
                    }
                    continue;
                }
                SymlinkMode::Skip => {
                    continue;
                }
                SymlinkMode::FollowFiles => {
                    // Если симлинк указывает на директорию — пропускаем (защита от циклов)
                    if entry_path.is_dir() {
                        continue;
                    }
                    // Симлинк на файл — копируем содержимое (продолжаем выполнение ниже)
                }
            }
        }

        if entry_path.is_dir() {
            std::fs::create_dir_all(&target_entry_path)
                .io_ctx(|| format!("Создание директории {}", target_entry_path.display()))?;
            copy_directory_contents_recursive(
                &entry_path,
                &target_entry_path,
                buffer,
                copy_single_file,
                is_cancelled,
                symlink_mode,
            )?;
        } else {
            copy_single_file(&entry_path, &target_entry_path, buffer)?;
        }
    }

    Ok(())
}

// === Общий async-обёртка ===

/// Запускает функцию в отдельном потоке и вызывает callback в GTK-потоке.
fn run_in_thread<F, C>(work: F, on_complete: C)
where
    F: FnOnce() -> FmResult<()> + Send + 'static,
    C: Fn(FmResult<()>) + Send + 'static,
{
    crate::thread_pool::spawn(move || {
        let result = work();
        glib::idle_add_once(move || {
            on_complete(result);
        });
    });
}

impl CopyManager {
    pub fn new(progress_reporter: ProgressReporter) -> Self {
        Self { progress_reporter }
    }

    pub fn copy_file_async<F>(&self, source_path: PathBuf, target_path: PathBuf, on_complete: F)
    where
        F: Fn(FmResult<()>) + 'static + Send,
    {
        debug!(source = %source_path.display(), target = %target_path.display(), "Starting async file copy");
        let reporter = self.progress_reporter.clone();
        run_in_thread(
            move || Self::copy_file_with_progress(&source_path, &target_path, &reporter),
            on_complete,
        );
    }

    pub fn copy_directory_async<F>(&self, source_path: PathBuf, target_path: PathBuf, symlink_mode: SymlinkMode, on_complete: F)
    where
        F: Fn(FmResult<()>) + 'static + Send,
    {
        debug!(source = %source_path.display(), target = %target_path.display(), ?symlink_mode, "Starting async directory copy");
        let reporter = self.progress_reporter.clone();
        run_in_thread(
            move || Self::copy_directory_with_progress(&source_path, &target_path, &reporter, symlink_mode),
            on_complete,
        );
    }

    pub fn copy_multiple_with_individual_progress_async<F>(
        multi_reporter: MultiFileProgressReporter,
        source_paths: Vec<PathBuf>,
        target_dir: PathBuf,
        symlink_mode: SymlinkMode,
        on_complete: F,
    ) where
        F: Fn(FmResult<()>) + 'static + Send,
    {
        debug!(count = source_paths.len(), target = %target_dir.display(), "Starting bulk file copy");
        run_in_thread(
            move || Self::copy_multiple_with_individual_progress(&source_paths, &target_dir, &multi_reporter, symlink_mode),
            on_complete,
        );
    }

    pub fn copy_multiple_with_expanded_progress_async<F>(
        multi_reporter: MultiFileProgressReporter,
        source_paths: Vec<PathBuf>,
        target_dir: PathBuf,
        symlink_mode: SymlinkMode,
        on_complete: F,
    ) where
        F: Fn(FmResult<()>) + 'static + Send,
    {
        debug!(count = source_paths.len(), target = %target_dir.display(), "Starting bulk copy with directory expansion");
        run_in_thread(
            move || Self::copy_multiple_with_expanded_progress(&source_paths, &target_dir, &multi_reporter, symlink_mode),
            on_complete,
        );
    }

    // === Сбор файлов из путей ===

    pub fn collect_all_files_from_paths(source_paths: &[PathBuf], symlink_mode: SymlinkMode) -> FmResult<Vec<(PathBuf, String)>> {
        let mut all_files = Vec::new();

        for source_path in source_paths {
            if source_path.is_file() {
                let file_name = source_path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                all_files.push((source_path.clone(), file_name));
            } else if source_path.is_dir() {
                let dir_files = Self::collect_files_from_directory(source_path, "", symlink_mode)?;
                all_files.extend(dir_files);
            }
        }

        Ok(all_files)
    }

    fn collect_files_from_directory(dir_path: &Path, prefix: &str, symlink_mode: SymlinkMode) -> FmResult<Vec<(PathBuf, String)>> {
        let mut files = Vec::new();
        let entries = std::fs::read_dir(dir_path)
            .io_ctx(|| format!("Чтение директории {}", dir_path.display()))?;

        let dir_name = if prefix.is_empty() {
            dir_path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string()
        } else {
            format!("{}/{}", prefix, dir_path.file_name()
                .unwrap_or_default()
                .to_string_lossy())
        };

        for entry in entries {
            let entry = entry
                .io_ctx(|| format!("Элемент в {}", dir_path.display()))?;
            let entry_path = entry.path();

            // Обработка симлинков: для Preserve/Skip — пропускаем (симлинки не участвуют в прогресс-баре).
            // Для FollowFiles — файловые симлинки добавляются, директории — пропускаются.
            if entry_path.is_symlink() {
                match symlink_mode {
                    SymlinkMode::Preserve | SymlinkMode::Skip => continue,
                    SymlinkMode::FollowFiles => {
                        if entry_path.is_dir() {
                            continue;
                        }
                        // Симлинк на файл — добавляем как обычный файл
                    }
                }
            }

            if entry_path.is_file() {
                let file_name = entry.file_name().to_string_lossy().to_string();
                let display_name = format!("{}/{}", dir_name, file_name);
                files.push((entry_path, display_name));
            } else if entry_path.is_dir() {
                let sub_files = Self::collect_files_from_directory(&entry_path, &dir_name, symlink_mode)?;
                files.extend(sub_files);
            }
        }

        Ok(files)
    }

    // === Копирование с expanded progress (папки раскрываются до файлов) ===

    fn copy_multiple_with_expanded_progress(
        source_paths: &[PathBuf],
        target_dir: &Path,
        progress_reporter: &MultiFileProgressReporter,
        symlink_mode: SymlinkMode,
    ) -> FmResult<()> {
        let all_files = Self::collect_all_files_from_paths(source_paths, symlink_mode)?;

        // Подсчитываем общий размер
        let mut total_size = 0u64;
        for (file_path, display_name) in &all_files {
            let file_size = file_path.metadata()
                .io_ctx(|| format!("Метаданные {}", file_path.display()))?
                .len();
            total_size += file_size;
            progress_reporter.set_file_total(display_name, file_size);
        }
        progress_reporter.set_total(total_size);

        // Копируем файлы последовательно
        let mut buffer = vec![0u8; BUFFER_SIZE];
        for (file_path, display_name) in &all_files {
            if progress_reporter.is_cancelled() {
                return Err(FmError::Cancelled);
            }

            progress_reporter.set_current_file(display_name);

            let target_file_path = Self::determine_target_path_for_expanded_copy(
                file_path, target_dir, source_paths
            )?;

            if let Some(parent) = target_file_path.parent() {
                std::fs::create_dir_all(parent)
                    .io_ctx(|| format!("Создание директории {}", parent.display()))?;
            }

            let copy_result = Self::copy_single_file_multi(
                file_path, &target_file_path, display_name, progress_reporter, &mut buffer
            );

            // Помечаем файл как завершённый независимо от результата
            progress_reporter.complete_current_file();
            copy_result?;
        }

        Ok(())
    }

    fn determine_target_path_for_expanded_copy(
        file_path: &Path,
        target_dir: &Path,
        source_paths: &[PathBuf],
    ) -> FmResult<PathBuf> {
        let source_root = source_paths.iter()
            .find(|src| file_path.starts_with(src))
            .ok_or_else(|| FmError::OrphanFile(file_path.to_path_buf()))?;

        if source_root.is_file() {
            let file_name = source_root.file_name()
                .ok_or_else(|| FmError::NoFileName(source_root.clone()))?;
            Ok(target_dir.join(file_name))
        } else {
            let dir_name = source_root.file_name()
                .ok_or_else(|| FmError::NoFileName(source_root.clone()))?;

            let relative_path = file_path.strip_prefix(source_root)
                .map_err(|_| FmError::StripPrefix {
                    child: file_path.to_path_buf(),
                    base: source_root.clone(),
                })?;

            Ok(target_dir.join(dir_name).join(relative_path))
        }
    }

    // === Копирование одного файла с MultiFileProgressReporter ===

    fn copy_single_file_multi(
        source_path: &Path,
        target_path: &Path,
        display_name: &str,
        reporter: &MultiFileProgressReporter,
        buffer: &mut [u8],
    ) -> FmResult<()> {
        copy_file_buffered(
            source_path,
            target_path,
            buffer,
            || reporter.is_cancelled(),
            |bytes| reporter.add_file_copied(display_name, bytes),
            || reporter.get_copied(),
        )
    }

    // === Копирование множественных файлов с individual progress ===

    fn copy_multiple_with_individual_progress(
        source_paths: &[PathBuf],
        target_dir: &Path,
        progress_reporter: &MultiFileProgressReporter,
        symlink_mode: SymlinkMode,
    ) -> FmResult<()> {
        // Подсчитываем общий размер и индивидуальные размеры
        let mut total_size = 0u64;
        for source_path in source_paths {
            let file_size = Self::calculate_total_size(source_path, symlink_mode)?;
            total_size += file_size;

            let file_name = source_path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            progress_reporter.set_file_total(&file_name, file_size);
        }
        progress_reporter.set_total(total_size);

        let mut buffer = vec![0u8; BUFFER_SIZE];
        for source_path in source_paths {
            if progress_reporter.is_cancelled() {
                return Err(FmError::Cancelled);
            }

            let file_name = source_path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let target_path = target_dir.join(source_path.file_name()
                .ok_or_else(|| FmError::NoFileName(source_path.clone()))?);

            progress_reporter.set_current_file(&file_name);

            let copy_result = if source_path.is_dir() {
                Self::copy_directory_with_individual_progress(source_path, &target_path, &file_name, progress_reporter, &mut buffer, symlink_mode)
            } else {
                Self::copy_single_file_multi(source_path, &target_path, &file_name, progress_reporter, &mut buffer)
            };

            // Помечаем файл как завершённый независимо от результата
            progress_reporter.complete_current_file();
            copy_result?;
        }

        Ok(())
    }

    // === Размеры файлов/директорий ===

    fn calculate_total_size(path: &Path, symlink_mode: SymlinkMode) -> FmResult<u64> {
        if path.is_dir() {
            Self::calculate_directory_size(path, symlink_mode)
        } else {
            let metadata = path.metadata()
                .io_ctx(|| format!("Метаданные {}", path.display()))?;
            Ok(metadata.len())
        }
    }

    fn calculate_directory_size(path: &Path, symlink_mode: SymlinkMode) -> FmResult<u64> {
        let mut total_size = 0u64;
        let entries = std::fs::read_dir(path)
            .io_ctx(|| format!("Чтение директории {}", path.display()))?;

        for entry in entries {
            let entry = entry
                .io_ctx(|| format!("Элемент в {}", path.display()))?;
            let entry_path = entry.path();

            // Симлинки: для FollowFiles файловые симлинки считаем по размеру target,
            // для Preserve/Skip — пропускаем (размер симлинка пренебрежим).
            if entry_path.is_symlink() {
                match symlink_mode {
                    SymlinkMode::Preserve | SymlinkMode::Skip => continue,
                    SymlinkMode::FollowFiles => {
                        if entry_path.is_dir() {
                            continue;
                        }
                        // Файловый симлинк — считаем размер target
                    }
                }
            }

            if entry_path.is_dir() {
                total_size += Self::calculate_directory_size(&entry_path, symlink_mode)?;
            } else {
                let metadata = entry_path.metadata()
                    .io_ctx(|| format!("Метаданные {}", entry_path.display()))?;
                total_size += metadata.len();
            }
        }

        Ok(total_size)
    }

    // === Копирование одного файла с ProgressReporter ===

    fn copy_file_with_progress(
        source_path: &Path,
        target_path: &Path,
        progress_reporter: &ProgressReporter,
    ) -> FmResult<()> {
        let metadata = source_path.metadata()
            .io_ctx(|| format!("Метаданные {}", source_path.display()))?;
        let total_size = metadata.len();
        progress_reporter.set_total(total_size);

        // Создаём родительские директории если нужно
        if let Some(parent) = target_path.parent() {
            std::fs::create_dir_all(parent)
                .io_ctx(|| format!("Создание директории {}", parent.display()))?;
        }

        let mut buffer = vec![0u8; BUFFER_SIZE];
        copy_file_buffered(
            source_path,
            target_path,
            &mut buffer,
            || progress_reporter.is_cancelled(),
            |bytes| { progress_reporter.add_copied(bytes); },
            || progress_reporter.get_copied(),
        )
    }

    fn copy_single_file_with_reporter(
        source_path: &Path,
        target_path: &Path,
        progress_reporter: &ProgressReporter,
        buffer: &mut [u8],
    ) -> FmResult<()> {
        copy_file_buffered(
            source_path,
            target_path,
            buffer,
            || progress_reporter.is_cancelled(),
            |bytes| { progress_reporter.add_copied(bytes); },
            || progress_reporter.get_copied(),
        )
    }

    // === Копирование директорий ===

    fn copy_directory_with_progress(
        source_path: &Path,
        target_path: &Path,
        progress_reporter: &ProgressReporter,
        symlink_mode: SymlinkMode,
    ) -> FmResult<()> {
        let total_size = Self::calculate_directory_size(source_path, symlink_mode)?;
        progress_reporter.set_total(total_size);

        std::fs::create_dir_all(target_path)
            .io_ctx(|| format!("Создание директории {}", target_path.display()))?;
        let mut buffer = vec![0u8; BUFFER_SIZE];
        Self::copy_directory_contents_with_reporter(source_path, target_path, progress_reporter, &mut buffer, symlink_mode)
    }

    fn copy_directory_contents_with_reporter(
        source_path: &Path,
        target_path: &Path,
        progress_reporter: &ProgressReporter,
        buffer: &mut [u8],
        symlink_mode: SymlinkMode,
    ) -> FmResult<()> {
        copy_directory_contents_recursive(
            source_path,
            target_path,
            buffer,
            &|src, dst, buf| Self::copy_single_file_with_reporter(src, dst, progress_reporter, buf),
            &|| progress_reporter.is_cancelled(),
            symlink_mode,
        )
    }

    fn copy_directory_with_individual_progress(
        source_path: &Path,
        target_path: &Path,
        file_name: &str,
        progress_reporter: &MultiFileProgressReporter,
        buffer: &mut [u8],
        symlink_mode: SymlinkMode,
    ) -> FmResult<()> {
        std::fs::create_dir_all(target_path)
            .io_ctx(|| format!("Создание директории {}", target_path.display()))?;

        copy_directory_contents_recursive(
            source_path,
            target_path,
            buffer,
            &|src, dst, buf| Self::copy_single_file_multi(src, dst, file_name, progress_reporter, buf),
            &|| progress_reporter.is_cancelled(),
            symlink_mode,
        )
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use std::sync::Arc;

    fn make_temp_file(dir: &Path, name: &str, content: &[u8]) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, content).unwrap();
        p
    }

    fn make_temp_dir(parent: &Path, name: &str) -> PathBuf {
        let p = parent.join(name);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    // === copy_file_buffered ===

    #[test]
    fn copy_file_buffered_copies_content() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.txt", b"hello world");
        let dst = tmp.path().join("dst.txt");
        let mut buf = vec![0u8; 1024];

        copy_file_buffered(&src, &dst, &mut buf, || false, |_| {}, || 0).unwrap();
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "hello world");
    }

    /// Главный тест правки: цель открывается с усечением, поэтому без отказа
    /// файл обнулялся бы ещё до чтения.
    #[test]
    fn copy_file_buffered_refuses_self_copy_and_keeps_content() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.txt", b"important");
        let mut buf = vec![0u8; 1024];

        let err = copy_file_buffered(&src, &src, &mut buf, || false, |_| {}, || 0).unwrap_err();
        assert!(matches!(err, FmError::SameFile(_)), "получено: {err:?}");
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "important");
    }

    #[cfg(unix)]
    #[test]
    fn copy_file_buffered_refuses_self_copy_through_symlink() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.txt", b"important");
        let link = tmp.path().join("link.txt");
        std::os::unix::fs::symlink(&src, &link).unwrap();
        let mut buf = vec![0u8; 1024];

        let err = copy_file_buffered(&src, &link, &mut buf, || false, |_| {}, || 0).unwrap_err();
        assert!(matches!(err, FmError::SameFile(_)), "получено: {err:?}");
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "important");
    }

    #[cfg(unix)]
    #[test]
    fn copy_file_buffered_refuses_self_copy_through_hard_link() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.txt", b"important");
        let twin = tmp.path().join("twin.txt");
        std::fs::hard_link(&src, &twin).unwrap();
        let mut buf = vec![0u8; 1024];

        let err = copy_file_buffered(&src, &twin, &mut buf, || false, |_| {}, || 0).unwrap_err();
        assert!(matches!(err, FmError::SameFile(_)), "получено: {err:?}");
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "important");
    }

    #[test]
    fn copy_file_buffered_cancellation() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "src.txt", b"data");
        let dst = tmp.path().join("dst.txt");
        let mut buf = vec![0u8; 1024];

        let err = copy_file_buffered(&src, &dst, &mut buf, || true, |_| {}, || 0).unwrap_err();
        assert!(err.is_cancelled());
    }

    #[test]
    fn copy_file_buffered_reports_progress() {
        let tmp = tempfile::TempDir::new().unwrap();
        let content = vec![42u8; 5000];
        let src = make_temp_file(tmp.path(), "src.bin", &content);
        let dst = tmp.path().join("dst.bin");
        let mut buf = vec![0u8; 1024];
        let total = Arc::new(AtomicU64::new(0));
        let total_c = total.clone();

        copy_file_buffered(
            &src, &dst, &mut buf,
            || false,
            move |bytes| { total_c.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed); },
            || 0,
        ).unwrap();

        assert_eq!(total.load(std::sync::atomic::Ordering::Relaxed), 5000);
    }

    #[test]
    fn copy_file_buffered_empty_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_file(tmp.path(), "empty.txt", b"");
        let dst = tmp.path().join("dst.txt");
        let mut buf = vec![0u8; 1024];

        copy_file_buffered(&src, &dst, &mut buf, || false, |_| {}, || 0).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap().len(), 0);
    }

    // === copy_directory_contents_recursive ===

    #[test]
    fn copy_dir_recursive() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_dir(tmp.path(), "src");
        make_temp_file(&src, "a.txt", b"aaa");
        let sub = make_temp_dir(&src, "sub");
        make_temp_file(&sub, "b.txt", b"bbb");

        let dst = make_temp_dir(tmp.path(), "dst");
        let mut buf = vec![0u8; 1024];

        copy_directory_contents_recursive(
            &src, &dst, &mut buf,
            &|s, d, b| copy_file_buffered(s, d, b, || false, |_| {}, || 0),
            &|| false,
            SymlinkMode::Preserve,
        ).unwrap();

        assert_eq!(std::fs::read_to_string(dst.join("a.txt")).unwrap(), "aaa");
        assert_eq!(std::fs::read_to_string(dst.join("sub/b.txt")).unwrap(), "bbb");
    }

    // === Symlink tests ===

    #[cfg(unix)]
    fn make_symlink(target: &Path, link_path: &Path) {
        std::os::unix::fs::symlink(target, link_path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn copy_dir_symlink_loop_skip_does_not_hang() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_dir(tmp.path(), "src");
        make_temp_file(&src, "a.txt", b"aaa");
        // Создаём симлинк-петлю: src/loop -> src
        make_symlink(&src, &src.join("loop"));

        let dst = make_temp_dir(tmp.path(), "dst");
        let mut buf = vec![0u8; 1024];

        copy_directory_contents_recursive(
            &src, &dst, &mut buf,
            &|s, d, b| copy_file_buffered(s, d, b, || false, |_| {}, || 0),
            &|| false,
            SymlinkMode::Skip,
        ).unwrap();

        assert_eq!(std::fs::read_to_string(dst.join("a.txt")).unwrap(), "aaa");
        assert!(!dst.join("loop").exists());
    }

    #[cfg(unix)]
    #[test]
    fn copy_dir_symlink_preserve_recreates_link() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_dir(tmp.path(), "src");
        let target_file = make_temp_file(tmp.path(), "target.txt", b"target_content");
        make_symlink(&target_file, &src.join("link.txt"));

        let dst = make_temp_dir(tmp.path(), "dst");
        let mut buf = vec![0u8; 1024];

        copy_directory_contents_recursive(
            &src, &dst, &mut buf,
            &|s, d, b| copy_file_buffered(s, d, b, || false, |_| {}, || 0),
            &|| false,
            SymlinkMode::Preserve,
        ).unwrap();

        let link_path = dst.join("link.txt");
        assert!(link_path.is_symlink());
        assert_eq!(std::fs::read_link(&link_path).unwrap(), target_file);
    }

    #[cfg(unix)]
    #[test]
    fn copy_dir_symlink_follow_files_copies_content() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = make_temp_dir(tmp.path(), "src");
        let target_file = make_temp_file(tmp.path(), "target.txt", b"follow_content");
        make_symlink(&target_file, &src.join("link.txt"));
        // Симлинк на директорию — должен быть пропущен
        let sub = make_temp_dir(tmp.path(), "sub");
        make_temp_file(&sub, "sub.txt", b"sub");
        make_symlink(&sub, &src.join("dir_link"));

        let dst = make_temp_dir(tmp.path(), "dst");
        let mut buf = vec![0u8; 1024];

        copy_directory_contents_recursive(
            &src, &dst, &mut buf,
            &|s, d, b| copy_file_buffered(s, d, b, || false, |_| {}, || 0),
            &|| false,
            SymlinkMode::FollowFiles,
        ).unwrap();

        // Файловый симлинк → содержимое скопировано как обычный файл
        let copied = dst.join("link.txt");
        assert!(!copied.is_symlink());
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), "follow_content");
        // Директорный симлинк → пропущен
        assert!(!dst.join("dir_link").exists());
    }

    #[cfg(unix)]
    #[test]
    fn calculate_directory_size_with_symlink_loop() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = make_temp_dir(tmp.path(), "d");
        make_temp_file(&dir, "a.txt", &[0u8; 100]);
        // Симлинк-петля
        make_symlink(&dir, &dir.join("loop"));

        // Не должно зависнуть
        let size = CopyManager::calculate_directory_size(&dir, SymlinkMode::Skip).unwrap();
        assert_eq!(size, 100);
    }

    #[cfg(unix)]
    #[test]
    fn collect_files_with_symlink_skip() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = make_temp_dir(tmp.path(), "d");
        make_temp_file(&dir, "a.txt", b"aaa");
        // Симлинк на файл
        make_symlink(&dir.join("a.txt"), &dir.join("link.txt"));
        // Симлинк-петля
        make_symlink(&dir, &dir.join("loop"));

        let result = CopyManager::collect_files_from_directory(&dir, "", SymlinkMode::Skip).unwrap();
        // Только реальный файл, симлинки пропущены
        assert_eq!(result.len(), 1);
        assert!(result[0].1.ends_with("a.txt"));
    }

    // === collect_all_files_from_paths ===

    #[test]
    fn collect_files_empty() {
        let result = CopyManager::collect_all_files_from_paths(&[], SymlinkMode::default()).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn collect_files_mix() {
        let tmp = tempfile::TempDir::new().unwrap();
        let f1 = make_temp_file(tmp.path(), "one.txt", b"1");
        let dir = make_temp_dir(tmp.path(), "mydir");
        make_temp_file(&dir, "two.txt", b"2");
        make_temp_file(&dir, "three.txt", b"3");

        let result = CopyManager::collect_all_files_from_paths(&[f1, dir], SymlinkMode::default()).unwrap();
        assert_eq!(result.len(), 3);
        // Первый — одиночный файл
        assert_eq!(result[0].1, "one.txt");
    }

    // === calculate_total_size / calculate_directory_size ===

    #[test]
    fn total_size_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let f = make_temp_file(tmp.path(), "data.bin", &[0u8; 1234]);
        assert_eq!(CopyManager::calculate_total_size(&f, SymlinkMode::default()).unwrap(), 1234);
    }

    #[test]
    fn total_size_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = make_temp_dir(tmp.path(), "d");
        make_temp_file(&dir, "a", &[0u8; 100]);
        make_temp_file(&dir, "b", &[0u8; 200]);
        assert_eq!(CopyManager::calculate_total_size(&dir, SymlinkMode::default()).unwrap(), 300);
    }

    #[test]
    fn directory_size_empty() {
        let tmp = tempfile::TempDir::new().unwrap();
        assert_eq!(CopyManager::calculate_directory_size(tmp.path(), SymlinkMode::default()).unwrap(), 0);
    }

    #[test]
    fn directory_size_nested() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sub = make_temp_dir(tmp.path(), "sub");
        make_temp_file(tmp.path(), "root.txt", &[0u8; 50]);
        make_temp_file(&sub, "child.txt", &[0u8; 75]);
        assert_eq!(CopyManager::calculate_directory_size(tmp.path(), SymlinkMode::default()).unwrap(), 125);
    }

    // === determine_target_path_for_expanded_copy ===

    #[test]
    fn target_path_for_single_file() {
        let src = PathBuf::from("/src/file.txt");
        let target_dir = PathBuf::from("/dst");
        let sources = vec![PathBuf::from("/src/file.txt")];

        let result = CopyManager::determine_target_path_for_expanded_copy(
            &src, &target_dir, &sources
        ).unwrap();
        assert_eq!(result, PathBuf::from("/dst/file.txt"));
    }

    #[test]
    fn target_path_for_file_in_dir() {
        let src = PathBuf::from("/src/mydir/sub/file.txt");
        let target_dir = PathBuf::from("/dst");
        let sources = vec![PathBuf::from("/src/mydir")];

        let result = CopyManager::determine_target_path_for_expanded_copy(
            &src, &target_dir, &sources
        ).unwrap();
        assert_eq!(result, PathBuf::from("/dst/mydir/sub/file.txt"));
    }

    #[test]
    fn target_path_orphan_error() {
        let src = PathBuf::from("/other/file.txt");
        let target_dir = PathBuf::from("/dst");
        let sources = vec![PathBuf::from("/src/mydir")];

        let err = CopyManager::determine_target_path_for_expanded_copy(
            &src, &target_dir, &sources
        ).unwrap_err();
        assert!(matches!(err, FmError::OrphanFile(_)));
    }
}
