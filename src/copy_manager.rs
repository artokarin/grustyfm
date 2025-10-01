use gtk::{glib, gio};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write, BufReader, BufWriter, Result as IoResult};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use crate::progress_dialog::{ProgressDialog, ProgressReporter, MultiFileProgressReporter};

const BUFFER_SIZE: usize = 1024 * 1024; // 1MB буфер для чтения

pub struct CopyManager {
    progress_dialog: Arc<ProgressDialog>,
    progress_reporter: ProgressReporter,
}

impl CopyManager {
    pub fn new(progress_reporter: ProgressReporter) -> Self {
        // Создаём фиктивный ProgressDialog для внутренних нужд
        let app = gtk::Application::new(Some("dummy.grustyfm.copy"), gio::ApplicationFlags::empty());
        let dummy_window = gtk::ApplicationWindow::new(&app);
        let dummy_dialog = ProgressDialog::new(&dummy_window, "Копирование", "");
        
        Self {
            progress_dialog: Arc::new(dummy_dialog),
            progress_reporter,
        }
    }

    pub fn copy_file_async<F>(
        &self,
        source_path: PathBuf,
        target_path: PathBuf,
        on_complete: F,
    ) where
        F: Fn(IoResult<()>) + 'static + Send,
    {
        let progress_reporter = self.progress_reporter.clone();
        
        // Запускаем копирование в отдельном потоке
        std::thread::spawn(move || {
            let result = Self::copy_file_with_progress(
                &source_path,
                &target_path,
                &progress_reporter,
            );
            
            // Вызываем callback в основном потоке
            glib::idle_add_once(move || {
                on_complete(result);
            });
        });
    }

    pub fn copy_directory_async<F>(
        &self,
        source_path: PathBuf,
        target_path: PathBuf,
        on_complete: F,
    ) where
        F: Fn(IoResult<()>) + 'static + Send,
    {
        let progress_reporter = self.progress_reporter.clone();
        
        // Запускаем копирование в отдельном потоке
        std::thread::spawn(move || {
            let result = Self::copy_directory_with_progress(
                &source_path,
                &target_path,
                &progress_reporter,
            );
            
            // Вызываем callback в основном потоке
            glib::idle_add_once(move || {
                on_complete(result);
            });
        });
    }

    // Новый метод для копирования множественных файлов/папок
    pub fn copy_multiple_async<F>(
        &self,
        source_paths: Vec<PathBuf>,
        target_dir: PathBuf,
        on_complete: F,
    ) where
        F: Fn(IoResult<()>) + 'static + Send,
    {
        let progress_reporter = self.progress_reporter.clone();
        
        // Запускаем копирование в отдельном потоке
        std::thread::spawn(move || {
            let result = Self::copy_multiple_with_progress(
                &source_paths,
                &target_dir,
                &progress_reporter,
            );
            
            // Вызываем callback в основном потоке
            glib::idle_add_once(move || {
                on_complete(result);
            });
        });
    }

    // Новый метод для копирования с MultiFileProgressReporter
    pub fn copy_multiple_with_individual_progress_async<F>(
        multi_reporter: MultiFileProgressReporter,
        source_paths: Vec<PathBuf>,
        target_dir: PathBuf,
        on_complete: F,
    ) where
        F: Fn(IoResult<()>) + 'static + Send,
    {
        // Запускаем копирование в отдельном потоке
        std::thread::spawn(move || {
            let result = Self::copy_multiple_with_individual_progress(
                &source_paths,
                &target_dir,
                &multi_reporter,
            );
            
            // Вызываем callback в основном потоке
            glib::idle_add_once(move || {
                on_complete(result);
            });
        });
    }

    // Функция для рекурсивного сбора всех файлов из папок и файлов
    pub fn collect_all_files_from_paths(source_paths: &[PathBuf]) -> IoResult<Vec<(PathBuf, String)>> {
        let mut all_files = Vec::new();
        
        for source_path in source_paths {
            if source_path.is_file() {
                // Добавляем файл как есть
                let file_name = source_path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                all_files.push((source_path.clone(), file_name));
            } else if source_path.is_dir() {
                // Рекурсивно собираем файлы из директории
                let dir_files = Self::collect_files_from_directory(source_path, "")?;
                all_files.extend(dir_files);
            }
        }
        
        Ok(all_files)
    }
    
    // Рекурсивно собирает файлы из одной директории
    fn collect_files_from_directory(dir_path: &Path, prefix: &str) -> IoResult<Vec<(PathBuf, String)>> {
        let mut files = Vec::new();
        let entries = std::fs::read_dir(dir_path)?;
        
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
            let entry = entry?;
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

    // Новый метод для копирования с расширением папок до файлов
    pub fn copy_multiple_with_expanded_progress_async<F>(
        multi_reporter: MultiFileProgressReporter,
        source_paths: Vec<PathBuf>,
        target_dir: PathBuf,
        on_complete: F,
    ) where
        F: Fn(IoResult<()>) + 'static + Send,
    {
        // Запускаем копирование в отдельном потоке
        std::thread::spawn(move || {
            let result = Self::copy_multiple_with_expanded_progress(
                &source_paths,
                &target_dir,
                &multi_reporter,
            );
            
            // Вызываем callback в основном потоке
            glib::idle_add_once(move || {
                on_complete(result);
            });
        });
    }
    
    fn copy_multiple_with_expanded_progress(
        source_paths: &[PathBuf],
        target_dir: &Path,
        progress_reporter: &MultiFileProgressReporter,
    ) -> IoResult<()> {
        // Сначала собираем все файлы, включая файлы из папок
        let all_files = Self::collect_all_files_from_paths(source_paths)?;
        
        // Подсчитываем общий размер всех файлов
        let mut total_size = 0u64;
        for (file_path, display_name) in &all_files {
            let file_size = file_path.metadata()?.len();
            total_size += file_size;
            progress_reporter.set_file_total(display_name, file_size);
        }
        progress_reporter.set_total(total_size);

        // Копируем файлы последовательно
        for (file_path, display_name) in &all_files {
            // Проверяем отмену операции
            if progress_reporter.is_cancelled() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "Операция отменена пользователем",
                ));
            }

            // Устанавливаем текущий копируемый файл
            progress_reporter.set_current_file(display_name);

            // Определяем целевой путь - ИСПРАВЛЯЕМ логику для сохранения структуры папок
            let target_file_path = Self::determine_target_path_for_expanded_copy(
                file_path, target_dir, source_paths
            )?;

            // Создаём родительские директории если нужно
            if let Some(parent) = target_file_path.parent() {
                std::fs::create_dir_all(parent)?;
            }

            let copy_result = Self::copy_single_file_with_individual_progress_by_display_name(
                file_path, &target_file_path, display_name, progress_reporter
            );

            match copy_result {
                Ok(()) => {
                    // Файл успешно скопирован - помечаем как завершенный
                    progress_reporter.complete_current_file();
                }
                Err(e) => {
                    // В случае ошибки тоже считаем файл завершенным
                    progress_reporter.complete_current_file();
                    return Err(e);
                }
            }
        }

        Ok(())
    }

    // Определяет правильный целевой путь для копирования с сохранением структуры папок
    fn determine_target_path_for_expanded_copy(
        file_path: &Path,
        target_dir: &Path,
        source_paths: &[PathBuf],
    ) -> IoResult<PathBuf> {
        // Находим исходную папку или файл, к которому принадлежит данный файл
        let source_root = source_paths.iter()
            .find(|src| file_path.starts_with(src))
            .ok_or_else(|| std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Файл не принадлежит ни одному из исходных путей"
            ))?;

        if source_root.is_file() {
            // Если исходный элемент - это файл, просто копируем его в целевую директорию
            let file_name = source_root.file_name()
                .ok_or_else(|| std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Не удалось получить имя файла"
                ))?;
            Ok(target_dir.join(file_name))
        } else {
            // Если исходный элемент - это директория, сохраняем структуру
            let dir_name = source_root.file_name()
                .ok_or_else(|| std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Не удалось получить имя директории"
                ))?;
            
            // Получаем относительный путь файла внутри исходной директории
            let relative_path = file_path.strip_prefix(source_root)
                .map_err(|_| std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Не удалось получить относительный путь"
                ))?;
            
            // Создаем полный целевой путь: target_dir/имя_папки/относительный_путь
            Ok(target_dir.join(dir_name).join(relative_path))
        }
    }

    fn copy_single_file_with_individual_progress_by_display_name(
        source_path: &Path,
        target_path: &Path,
        display_name: &str,
        progress_reporter: &MultiFileProgressReporter,
    ) -> IoResult<()> {
        let source_file = File::open(source_path)?;
        let mut reader = BufReader::with_capacity(BUFFER_SIZE, source_file);

        let target_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(target_path)?;
        let mut writer = BufWriter::with_capacity(BUFFER_SIZE, target_file);

        let mut buffer = vec![0u8; BUFFER_SIZE];

        loop {
            // Проверяем отмену операции
            if progress_reporter.is_cancelled() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "Операция отменена пользователем",
                ));
            }

            let bytes_read = reader.read(&mut buffer)?;
            if bytes_read == 0 {
                break; // Конец файла
            }

            writer.write_all(&buffer[..bytes_read])?;
            progress_reporter.add_file_copied(display_name, bytes_read as u64);

            // Небольшая пауза
            if progress_reporter.get_copied() % (BUFFER_SIZE as u64 * 5) == 0 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }

        writer.flush()?;
        Ok(())
    }

    fn copy_multiple_with_individual_progress(
        source_paths: &[PathBuf],
        target_dir: &Path,
        progress_reporter: &MultiFileProgressReporter,
    ) -> IoResult<()> {
        // Сначала подсчитываем общий размер всех файлов и индивидуальные размеры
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

        // Копируем файлы последовательно
        for source_path in source_paths {
            // Проверяем отмену операции
            if progress_reporter.is_cancelled() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "Операция отменена пользователем",
                ));
            }

            let file_name = source_path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let target_path = target_dir.join(source_path.file_name().unwrap());

            // Устанавливаем текущий копируемый файл
            progress_reporter.set_current_file(&file_name);

            let copy_result = if source_path.is_dir() {
                // Копируем директорию с индивидуальным прогрессом
                Self::copy_directory_with_individual_progress(source_path, &target_path, &file_name, progress_reporter)
            } else {
                // Копируем файл с индивидуальным прогрессом
                Self::copy_file_with_individual_progress(source_path, &target_path, &file_name, progress_reporter)
            };

            match copy_result {
                Ok(()) => {
                    // Файл успешно скопирован - помечаем как завершенный
                    progress_reporter.complete_current_file();
                }
                Err(e) => {
                    // В случае ошибки тоже считаем файл завершенным
                    progress_reporter.complete_current_file();
                    return Err(e);
                }
            }
        }

        Ok(())
    }

    fn copy_multiple_with_progress(
        source_paths: &[PathBuf],
        target_dir: &Path,
        progress_reporter: &ProgressReporter,
    ) -> IoResult<()> {
        // Сначала подсчитываем общий размер всех файлов
        let mut total_size = 0u64;
        for source_path in source_paths {
            total_size += Self::calculate_total_size(source_path)?;
        }
        progress_reporter.set_total(total_size);

        // Копируем файлы последовательно
        for source_path in source_paths {
            // Проверяем отмену операции
            if progress_reporter.is_cancelled() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "Операция отменена пользователем",
                ));
            }

            let file_name = source_path.file_name().unwrap();
            let target_path = target_dir.join(file_name);

            if source_path.is_dir() {
                // Копируем директорию без установки нового total (используем общий)
                Self::copy_directory_contents_with_progress_no_total(source_path, &target_path, progress_reporter)?;
            } else {
                // Копируем файл без установки нового total (используем общий)
                Self::copy_single_file_with_progress(source_path, &target_path, progress_reporter)?;
            }
        }

        Ok(())
    }

    fn calculate_total_size(path: &Path) -> IoResult<u64> {
        if path.is_dir() {
            Self::calculate_directory_size(path)
        } else {
            let metadata = path.metadata()?;
            Ok(metadata.len())
        }
    }

    fn copy_file_with_progress(
        source_path: &Path,
        target_path: &Path,
        progress_reporter: &ProgressReporter,
    ) -> IoResult<()> {
        // Получаем размер файла
        let metadata = source_path.metadata()?;
        let total_size = metadata.len();
        progress_reporter.set_total(total_size);

        // Открываем файлы
        let source_file = File::open(source_path)?;
        let mut reader = BufReader::with_capacity(BUFFER_SIZE, source_file);

        // Создаём родительские директории если нужно
        if let Some(parent) = target_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let target_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(target_path)?;
        let mut writer = BufWriter::with_capacity(BUFFER_SIZE, target_file);

        // Копируем файл порциями
        let mut buffer = vec![0u8; BUFFER_SIZE];
        let mut total_copied = 0u64;

        loop {
            // Проверяем отмену операции
            if progress_reporter.is_cancelled() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "Операция отменена пользователем",
                ));
            }

            let bytes_read = reader.read(&mut buffer)?;
            if bytes_read == 0 {
                break; // Конец файла
            }

            writer.write_all(&buffer[..bytes_read])?;
            total_copied += bytes_read as u64;
            progress_reporter.add_copied(bytes_read as u64);

            // Небольшая пауза чтобы не нагружать систему
            if total_copied % (BUFFER_SIZE as u64 * 10) == 0 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }

        writer.flush()?;
        Ok(())
    }

    fn copy_directory_with_progress(
        source_path: &Path,
        target_path: &Path,
        progress_reporter: &ProgressReporter,
    ) -> IoResult<()> {
        // Сначала подсчитываем общий размер
        let total_size = Self::calculate_directory_size(source_path)?;
        progress_reporter.set_total(total_size);

        // Создаём целевую директорию
        std::fs::create_dir_all(target_path)?;

        // Копируем содержимое рекурсивно
        Self::copy_directory_contents_with_progress(source_path, target_path, progress_reporter)
    }

    // Версия без установки общего размера - для использования в множественном копировании
    fn copy_directory_contents_with_progress_no_total(
        source_path: &Path,
        target_path: &Path,
        progress_reporter: &ProgressReporter,
    ) -> IoResult<()> {
        // Создаём целевую директорию
        std::fs::create_dir_all(target_path)?;

        // Копируем содержимое рекурсивно
        Self::copy_directory_contents_with_progress(source_path, target_path, progress_reporter)
    }

    fn copy_directory_contents_with_progress(
        source_path: &Path,
        target_path: &Path,
        progress_reporter: &ProgressReporter,
    ) -> IoResult<()> {
        let entries = std::fs::read_dir(source_path)?;

        for entry in entries {
            let entry = entry?;
            let entry_path = entry.path();
            let entry_name = entry.file_name();
            let target_entry_path = target_path.join(entry_name);

            // Проверяем отмену операции
            if progress_reporter.is_cancelled() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "Операция отменена пользователем",
                ));
            }

            if entry_path.is_dir() {
                // Рекурсивно копируем поддиректории
                std::fs::create_dir_all(&target_entry_path)?;
                Self::copy_directory_contents_with_progress(
                    &entry_path,
                    &target_entry_path,
                    progress_reporter,
                )?;
            } else {
                // Копируем файл
                Self::copy_single_file_with_progress(
                    &entry_path,
                    &target_entry_path,
                    progress_reporter,
                )?;
            }
        }

        Ok(())
    }

    fn copy_single_file_with_progress(
        source_path: &Path,
        target_path: &Path,
        progress_reporter: &ProgressReporter,
    ) -> IoResult<()> {
        let source_file = File::open(source_path)?;
        let mut reader = BufReader::with_capacity(BUFFER_SIZE, source_file);

        let target_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(target_path)?;
        let mut writer = BufWriter::with_capacity(BUFFER_SIZE, target_file);

        let mut buffer = vec![0u8; BUFFER_SIZE];

        loop {
            // Проверяем отмену операции
            if progress_reporter.is_cancelled() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "Операция отменена пользователем",
                ));
            }

            let bytes_read = reader.read(&mut buffer)?;
            if bytes_read == 0 {
                break; // Конец файла
            }

            writer.write_all(&buffer[..bytes_read])?;
            progress_reporter.add_copied(bytes_read as u64);

            // Небольшая пауза
            if progress_reporter.get_copied() % (BUFFER_SIZE as u64 * 5) == 0 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }

        writer.flush()?;
        Ok(())
    }

    fn calculate_directory_size(path: &Path) -> IoResult<u64> {
        let mut total_size = 0u64;
        let entries = std::fs::read_dir(path)?;

        for entry in entries {
            let entry = entry?;
            let entry_path = entry.path();

            if entry_path.is_dir() {
                total_size += Self::calculate_directory_size(&entry_path)?;
            } else {
                let metadata = entry_path.metadata()?;
                total_size += metadata.len();
            }
        }

        Ok(total_size)
    }

    // Удаляем start_progress_update, так как теперь progress обновляется напрямую через ProgressReporter

    pub fn is_cancelled(&self) -> bool {
        self.progress_reporter.is_cancelled()
    }

    // Новые методы для копирования с индивидуальным прогрессом
    fn copy_file_with_individual_progress(
        source_path: &Path,
        target_path: &Path,
        file_name: &str,
        progress_reporter: &MultiFileProgressReporter,
    ) -> IoResult<()> {
        let source_file = File::open(source_path)?;
        let mut reader = BufReader::with_capacity(BUFFER_SIZE, source_file);

        // Создаём родительские директории если нужно
        if let Some(parent) = target_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let target_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(target_path)?;
        let mut writer = BufWriter::with_capacity(BUFFER_SIZE, target_file);

        let mut buffer = vec![0u8; BUFFER_SIZE];

        loop {
            // Проверяем отмену операции
            if progress_reporter.is_cancelled() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "Операция отменена пользователем",
                ));
            }

            let bytes_read = reader.read(&mut buffer)?;
            if bytes_read == 0 {
                break; // Конец файла
            }

            writer.write_all(&buffer[..bytes_read])?;
            progress_reporter.add_file_copied(file_name, bytes_read as u64);

            // Небольшая пауза
            if progress_reporter.get_copied() % (BUFFER_SIZE as u64 * 5) == 0 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }

        writer.flush()?;
        Ok(())
    }

    fn copy_directory_with_individual_progress(
        source_path: &Path,
        target_path: &Path,
        file_name: &str,
        progress_reporter: &MultiFileProgressReporter,
    ) -> IoResult<()> {
        // Создаём целевую директорию
        std::fs::create_dir_all(target_path)?;

        // Копируем содержимое рекурсивно
        Self::copy_directory_contents_with_individual_progress(source_path, target_path, file_name, progress_reporter)
    }

    fn copy_directory_contents_with_individual_progress(
        source_path: &Path,
        target_path: &Path,
        file_name: &str,
        progress_reporter: &MultiFileProgressReporter,
    ) -> IoResult<()> {
        let entries = std::fs::read_dir(source_path)?;

        for entry in entries {
            let entry = entry?;
            let entry_path = entry.path();
            let entry_name = entry.file_name();
            let target_entry_path = target_path.join(entry_name);

            // Проверяем отмену операции
            if progress_reporter.is_cancelled() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "Операция отменена пользователем",
                ));
            }

            if entry_path.is_dir() {
                // Рекурсивно копируем поддиректории
                std::fs::create_dir_all(&target_entry_path)?;
                Self::copy_directory_contents_with_individual_progress(
                    &entry_path,
                    &target_entry_path,
                    file_name,
                    progress_reporter,
                )?;
            } else {
                // Копируем файл
                Self::copy_single_file_with_individual_progress(
                    &entry_path,
                    &target_entry_path,
                    file_name,
                    progress_reporter,
                )?;
            }
        }

        Ok(())
    }

    fn copy_single_file_with_individual_progress(
        source_path: &Path,
        target_path: &Path,
        file_name: &str,
        progress_reporter: &MultiFileProgressReporter,
    ) -> IoResult<()> {
        let source_file = File::open(source_path)?;
        let mut reader = BufReader::with_capacity(BUFFER_SIZE, source_file);

        let target_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(target_path)?;
        let mut writer = BufWriter::with_capacity(BUFFER_SIZE, target_file);

        let mut buffer = vec![0u8; BUFFER_SIZE];

        loop {
            // Проверяем отмену операции
            if progress_reporter.is_cancelled() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "Операция отменена пользователем",
                ));
            }

            let bytes_read = reader.read(&mut buffer)?;
            if bytes_read == 0 {
                break; // Конец файла
            }

            writer.write_all(&buffer[..bytes_read])?;
            progress_reporter.add_file_copied(file_name, bytes_read as u64);

            // Небольшая пауза
            if progress_reporter.get_copied() % (BUFFER_SIZE as u64 * 5) == 0 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }

        writer.flush()?;
        Ok(())
    }
}