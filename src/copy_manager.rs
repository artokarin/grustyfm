use gtk::glib;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use tracing::debug;
use crate::errors::{FmError, FmResult, IoContext};
use crate::progress_dialog::{ProgressReporter, MultiFileProgressReporter};

const BUFFER_SIZE: usize = 1024 * 1024; // 1MB буфер для чтения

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
    buffer: &mut Vec<u8>,
    is_cancelled: impl Fn() -> bool,
    on_bytes_copied: impl Fn(u64),
    total_copied: impl Fn() -> u64,
) -> FmResult<()> {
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
        if total_copied() % (BUFFER_SIZE as u64 * 5) == 0 {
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
fn copy_directory_contents_recursive(
    source_path: &Path,
    target_path: &Path,
    buffer: &mut Vec<u8>,
    copy_single_file: &dyn Fn(&Path, &Path, &mut Vec<u8>) -> FmResult<()>,
    is_cancelled: &dyn Fn() -> bool,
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

        if entry_path.is_dir() {
            std::fs::create_dir_all(&target_entry_path)
                .io_ctx(|| format!("Создание директории {}", target_entry_path.display()))?;
            copy_directory_contents_recursive(
                &entry_path,
                &target_entry_path,
                buffer,
                copy_single_file,
                is_cancelled,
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

    pub fn copy_directory_async<F>(&self, source_path: PathBuf, target_path: PathBuf, on_complete: F)
    where
        F: Fn(FmResult<()>) + 'static + Send,
    {
        debug!(source = %source_path.display(), target = %target_path.display(), "Starting async directory copy");
        let reporter = self.progress_reporter.clone();
        run_in_thread(
            move || Self::copy_directory_with_progress(&source_path, &target_path, &reporter),
            on_complete,
        );
    }

    pub fn copy_multiple_with_individual_progress_async<F>(
        multi_reporter: MultiFileProgressReporter,
        source_paths: Vec<PathBuf>,
        target_dir: PathBuf,
        on_complete: F,
    ) where
        F: Fn(FmResult<()>) + 'static + Send,
    {
        debug!(count = source_paths.len(), target = %target_dir.display(), "Starting bulk file copy");
        run_in_thread(
            move || Self::copy_multiple_with_individual_progress(&source_paths, &target_dir, &multi_reporter),
            on_complete,
        );
    }

    pub fn copy_multiple_with_expanded_progress_async<F>(
        multi_reporter: MultiFileProgressReporter,
        source_paths: Vec<PathBuf>,
        target_dir: PathBuf,
        on_complete: F,
    ) where
        F: Fn(FmResult<()>) + 'static + Send,
    {
        debug!(count = source_paths.len(), target = %target_dir.display(), "Starting bulk copy with directory expansion");
        run_in_thread(
            move || Self::copy_multiple_with_expanded_progress(&source_paths, &target_dir, &multi_reporter),
            on_complete,
        );
    }

    // === Сбор файлов из путей ===

    pub fn collect_all_files_from_paths(source_paths: &[PathBuf]) -> FmResult<Vec<(PathBuf, String)>> {
        let mut all_files = Vec::new();

        for source_path in source_paths {
            if source_path.is_file() {
                let file_name = source_path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                all_files.push((source_path.clone(), file_name));
            } else if source_path.is_dir() {
                let dir_files = Self::collect_files_from_directory(source_path, "")?;
                all_files.extend(dir_files);
            }
        }

        Ok(all_files)
    }

    fn collect_files_from_directory(dir_path: &Path, prefix: &str) -> FmResult<Vec<(PathBuf, String)>> {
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

            if entry_path.is_file() {
                let file_name = entry.file_name().to_string_lossy().to_string();
                let display_name = format!("{}/{}", dir_name, file_name);
                files.push((entry_path, display_name));
            } else if entry_path.is_dir() {
                let sub_files = Self::collect_files_from_directory(&entry_path, &dir_name)?;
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
    ) -> FmResult<()> {
        let all_files = Self::collect_all_files_from_paths(source_paths)?;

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
        buffer: &mut Vec<u8>,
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
    ) -> FmResult<()> {
        // Подсчитываем общий размер и индивидуальные размеры
        let mut total_size = 0u64;
        for source_path in source_paths {
            let file_size = Self::calculate_total_size(source_path)?;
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
                Self::copy_directory_with_individual_progress(source_path, &target_path, &file_name, progress_reporter, &mut buffer)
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

    fn calculate_total_size(path: &Path) -> FmResult<u64> {
        if path.is_dir() {
            Self::calculate_directory_size(path)
        } else {
            let metadata = path.metadata()
                .io_ctx(|| format!("Метаданные {}", path.display()))?;
            Ok(metadata.len())
        }
    }

    fn calculate_directory_size(path: &Path) -> FmResult<u64> {
        let mut total_size = 0u64;
        let entries = std::fs::read_dir(path)
            .io_ctx(|| format!("Чтение директории {}", path.display()))?;

        for entry in entries {
            let entry = entry
                .io_ctx(|| format!("Элемент в {}", path.display()))?;
            let entry_path = entry.path();

            if entry_path.is_dir() {
                total_size += Self::calculate_directory_size(&entry_path)?;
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
        buffer: &mut Vec<u8>,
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
    ) -> FmResult<()> {
        let total_size = Self::calculate_directory_size(source_path)?;
        progress_reporter.set_total(total_size);

        std::fs::create_dir_all(target_path)
            .io_ctx(|| format!("Создание директории {}", target_path.display()))?;
        let mut buffer = vec![0u8; BUFFER_SIZE];
        Self::copy_directory_contents_with_reporter(source_path, target_path, progress_reporter, &mut buffer)
    }

    fn copy_directory_contents_with_reporter(
        source_path: &Path,
        target_path: &Path,
        progress_reporter: &ProgressReporter,
        buffer: &mut Vec<u8>,
    ) -> FmResult<()> {
        copy_directory_contents_recursive(
            source_path,
            target_path,
            buffer,
            &|src, dst, buf| Self::copy_single_file_with_reporter(src, dst, progress_reporter, buf),
            &|| progress_reporter.is_cancelled(),
        )
    }

    fn copy_directory_with_individual_progress(
        source_path: &Path,
        target_path: &Path,
        file_name: &str,
        progress_reporter: &MultiFileProgressReporter,
        buffer: &mut Vec<u8>,
    ) -> FmResult<()> {
        std::fs::create_dir_all(target_path)
            .io_ctx(|| format!("Создание директории {}", target_path.display()))?;

        copy_directory_contents_recursive(
            source_path,
            target_path,
            buffer,
            &|src, dst, buf| Self::copy_single_file_multi(src, dst, file_name, progress_reporter, buf),
            &|| progress_reporter.is_cancelled(),
        )
    }

}
