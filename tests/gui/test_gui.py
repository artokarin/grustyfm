"""GUI-тесты grustyfm через AT-SPI.

Запуск: pytest tests/gui/ -v
Требуется собранный debug-бинарник и реальный дисплей (см. driver.py).
"""

import os
import time

import pytest

from driver import App, keyboard_supported


NEEDS_KEYBOARD = pytest.mark.skipif(
    not keyboard_supported(),
    reason="клавиатура доступна только на своём дисплее без WM: "
           "env -u WAYLAND_DISPLAY xvfb-run -a dbus-run-session -- pytest tests/gui/",
)


@pytest.fixture
def app():
    """Приложение с известным содержимым домашнего каталога."""
    instance = App(
        files=["alpha.txt", "beta.txt", "gamma.log", ".hidden"],
        dirs=["subdir"],
    )
    try:
        yield instance
    finally:
        instance.close()


@pytest.fixture
def app_with_link():
    """Каталог с битой символической ссылкой."""
    instance = App(
        files=["alpha.txt"],
        links={"broken.link": "/nonexistent_target_12345"},
    )
    try:
        yield instance
    finally:
        instance.close()


def test_window_opens(app):
    assert len(app.window_titles()) == 1


def test_panels_show_directory_contents(app):
    names = app.panel_files(0)
    assert {"alpha.txt", "beta.txt", "gamma.log", "subdir"} <= set(names)


def test_both_panels_start_in_home(app):
    assert set(app.panel_files(0)) == set(app.panel_files(1))


def test_toolbar_buttons_present(app):
    for label in [
        "F2 Переименовать",
        "F3 Просмотр",
        "F4 Править",
        "F5 Копия",
        "F6 Переместить",
        "F7 Папка",
        "F8 Удалить",
    ]:
        assert app.find("push button", label) is not None


def test_create_directory(app):
    """Полный сценарий: кнопка -> диалог -> ввод -> результат на диске."""
    app.click("F7 Папка")
    dialog = app.wait_for_dialog("Создать новую папку")

    app.type_into(app.find("text", root=dialog), "новая_папка")
    app.click("Создать", root=dialog)

    app.wait_for_dialog_closed("Создать новую папку")
    assert app.exists("новая_папка"), "папка не создана на диске"
    app.wait_for_file_in_panel("новая_папка")


def test_create_directory_cancel_does_nothing(app):
    app.click("F7 Папка")
    dialog = app.wait_for_dialog("Создать новую папку")

    app.type_into(app.find("text", root=dialog), "не_должна_появиться")
    app.click("Отмена", root=dialog)

    app.wait_for_dialog_closed("Создать новую папку")
    assert not app.exists("не_должна_появиться")


def test_empty_name_keeps_dialog_open(app):
    """Пустое имя не должно ни создавать каталог, ни ронять приложение."""
    app.click("F7 Папка")
    dialog = app.wait_for_dialog("Создать новую папку")
    app.click("Создать", root=dialog)

    # Диалог не закрылся — ввод отвергнут
    assert "Создать новую папку" in app.window_titles()
    assert app.proc.poll() is None, "приложение упало"


@NEEDS_KEYBOARD
def test_hotkey_opens_create_dialog(app):
    """F7 должна делать то же, что кнопка тулбара."""
    app.press("F7")
    app.wait_for_dialog("Создать новую папку")


@NEEDS_KEYBOARD
def test_tab_switches_panel_and_selects_first_item(app):
    """Tab перехватывается окном: переключает панель и выделяет первый элемент."""
    app.press("Tab")
    # Первый элемент — «..», директория: просмотр для неё недоступен
    assert not app.selection_active()


@NEEDS_KEYBOARD
def test_arrow_keys_move_cursor(app):
    """Стрелки водят курсор по списку."""
    assert app.focused_row() == ".."
    app.focus_row("subdir")
    app.focus_row("alpha.txt")


@NEEDS_KEYBOARD
def test_view_button_disabled_for_directory(app):
    """На директории просмотр недоступен."""
    app.focus_row("subdir")
    assert not app.selection_active()


@NEEDS_KEYBOARD
def test_enter_navigates_into_directory(app):
    app.focus_row("subdir")
    app.press("Return")
    time.sleep(1.5)
    assert app.panel_files(0) == [".."], "не вошли в пустой subdir"


@NEEDS_KEYBOARD
def test_ctrl_h_toggles_hidden_files(app):
    """Ctrl+H — проверка, что сочетания с модификаторами доходят."""
    assert ".hidden" not in app.panel_files(0)
    app.press("h", mods=["ctrl"])
    time.sleep(1)
    assert ".hidden" in app.panel_files(0), "Ctrl+H не показал скрытые файлы"


@NEEDS_KEYBOARD
def test_copy_selected_file_to_other_panel(app):
    """Сквозной сценарий копирования: правая панель в subdir, файл из левой -> F5."""
    # Правая панель -> subdir
    app.press("Tab")
    app.focus_row("subdir")
    app.press("Return")
    time.sleep(1.5)
    assert app.panel_files(1) == [".."], "правая панель не вошла в subdir"

    # Обратно в левую, выделяем последний файл списка
    app.press("Tab")
    app.focus_row("gamma.log")
    app.select_current_row()

    app.press("F5")
    dialog = app.wait_for_dialog("Копировать файлы")
    app.click("Копировать", root=dialog)
    app.wait_for_dialog_closed("Копировать файлы")

    time.sleep(2.5)
    assert os.listdir(app.path("subdir")) == ["gamma.log"], \
        f"ожидался gamma.log, получено {os.listdir(app.path('subdir'))}"


def _copy_gamma_into_subdir(app):
    """Готовит копирование gamma.log из левой панели в subdir правой."""
    app.press("Tab")
    app.focus_row("subdir")
    app.press("Return")
    time.sleep(1.5)
    app.press("Tab")
    app.focus_row("gamma.log")
    app.select_current_row()
    app.press("F5")
    return app.wait_for_dialog("Копировать файлы")


@NEEDS_KEYBOARD
def test_copy_progress_dialog_can_be_closed(app):
    """После копирования кнопка «Закрыть» должна закрывать окно прогресса.

    Раньше обработчик кнопки только выставлял флаг отмены, поэтому окно,
    сменив подпись на «Закрыть», перестать существовать не могло.
    """
    dialog = _copy_gamma_into_subdir(app)
    app.click("Копировать", root=dialog)

    progress = app.wait_for_dialog("Копирование файлов")
    app.click("Закрыть", root=progress)
    app.wait_for_dialog_closed("Копирование файлов")


@NEEDS_KEYBOARD
def test_toolbar_buttons_are_wired(app):
    """Каждую кнопку нужно нажать по-настоящему.

    Клики разведены в разметке (`clicked => $handle_...() swapped`), а имя
    обработчика ищется в рантайме — опечатку в .blp компилятор не поймает,
    и кнопка просто молча перестанет работать.

    F4 не жмём: она запускает внешний редактор. F3 последней — окно просмотра
    остаётся открытым и сместило бы поиск виджетов.
    """
    # Правая панель в subdir: перенос в ту же папку запрещён
    app.press("Tab")
    app.focus_row("subdir")
    app.press("Return")
    time.sleep(1.5)
    app.press("Tab")

    # Только последняя строка выделяется ровно одна: Shift+Down расширяет
    # выделение вниз (см. driver.select_current_row)
    app.focus_row("gamma.log")
    app.select_current_row()

    for label, title in [
        ("F2 Переименовать", "Переименовать файл"),
        ("F5 Копия", "Копировать файлы"),
        ("F7 Папка", "Создать новую папку"),
    ]:
        app.click(label)
        app.click("Отмена", root=app.wait_for_dialog(title))
        app.wait_for_dialog_closed(title)

    # F8 — AlertDialog без заголовка, отменяем
    app.click("F8 Удалить")
    app.click("Отмена", root=app.app_root())
    time.sleep(1)
    assert app.exists("gamma.log"), "удаление отменено — файл должен остаться"

    # F6 уносит файл, поэтому после диалогов
    app.click("F6 Переместить")
    assert app.find("label", "Перемещено") is not None
    assert app.exists("subdir", "gamma.log")

    # F3 — окно просмотра, в заголовке полный путь.
    # beta.txt теперь последняя строка, поэтому выделится ровно она
    app.focus_row("beta.txt")
    app.select_current_row()
    app.click("F3 Просмотр")
    for _ in range(20):
        time.sleep(0.25)
        if any(t.startswith("Просмотр") for t in app.window_titles()):
            break
    else:
        raise AssertionError(f"F3 не открыла просмотр: {app.window_titles()}")


@NEEDS_KEYBOARD
def test_move_reports_result_with_toast(app):
    """По завершении перемещения показывается итоговое уведомление."""
    app.press("Tab")
    app.focus_row("subdir")
    app.press("Return")
    time.sleep(1.5)

    app.press("Tab")
    app.focus_row("gamma.log")
    app.select_current_row()
    app.press("F6")

    # find ждёт появления, поэтому отдельная пауза не нужна
    assert app.find("label", "Перемещено") is not None

    assert app.exists("subdir", "gamma.log")
    assert not app.exists("gamma.log")


@NEEDS_KEYBOARD
def test_copy_into_same_folder_is_blocked(app):
    """Обе панели открыты в одной папке — копировать некуда.

    Раньше это запускало копирование файла в себя, а оно его уничтожало:
    цель открывается с усечением ещё до чтения источника.
    """
    before = os.path.getsize(app.path("gamma.log"))

    app.focus_row("gamma.log")
    app.select_current_row()
    app.press("F5")

    time.sleep(1.5)
    assert app.window_titles() == [""], f"открылось лишнее окно: {app.window_titles()}"
    assert os.path.getsize(app.path("gamma.log")) == before, "файл повреждён"


@NEEDS_KEYBOARD
def test_move_into_same_folder_is_blocked(app):
    """То же для F6: перемещать файл в его собственную папку незачем."""
    app.focus_row("gamma.log")
    app.select_current_row()
    app.press("F6")

    time.sleep(1.5)
    assert app.window_titles() == [""], f"открылось лишнее окно: {app.window_titles()}"
    assert app.exists("gamma.log")


@NEEDS_KEYBOARD
def test_copy_empty_file_completes(app):
    """Пустой файл: нулевой размер — это не «размер ещё не посчитан».

    Раньше диалог навсегда застревал в «Подготовка...», потому что признаком
    завершения было `copied > 0`, а копировать было нечего; кнопка так и
    оставалась «Отменить».
    """
    os.truncate(app.path("gamma.log"), 0)

    dialog = _copy_gamma_into_subdir(app)
    app.click("Копировать", root=dialog)

    progress = app.wait_for_dialog("Копирование файлов")
    app.click("Закрыть", root=progress)
    app.wait_for_dialog_closed("Копирование файлов")

    assert os.path.getsize(app.path("subdir", "gamma.log")) == 0


@NEEDS_KEYBOARD
def test_checksum_results_dialog_is_reachable(app):
    """Окно результатов MD5 не должно блокироваться диалогом копирования.

    Диалог прогресса модальный, поэтому он обязан закрыться сам — иначе
    перехватывает ввод и до результатов не добраться.
    """
    dialog = _copy_gamma_into_subdir(app)

    # GtkSwitch виден как «check box», а имя берёт из своего тултипа
    switch = app.find(
        "check box",
        "Включить проверку целостности файлов с помощью MD5",
        root=dialog,
    )
    switch.do_action(0)
    app.click("Копировать", root=dialog)

    results = app.wait_for_dialog("Результат проверки контрольных сумм")
    app.wait_for_dialog_closed("Копирование файлов")

    app.click("Закрыть", root=results)
    app.wait_for_dialog_closed("Результат проверки контрольных сумм")


def test_broken_symlink_is_listed(app_with_link):
    """Битая ссылка видна в панели: по ней не резолвится metadata(),
    и раньше запись молча выбрасывалась из листинга."""
    assert "broken.link" in app_with_link.panel_files(0)


@NEEDS_KEYBOARD
def test_broken_symlink_can_be_deleted(app_with_link):
    """Раз ссылка видна — её должно быть можно выделить и удалить."""
    app = app_with_link
    app.focus_row("broken.link")
    app.select_current_row()

    app.press("F8")
    app.click("Удалить", root=app.app_root())

    time.sleep(2)
    assert not app.lexists("broken.link"), "битая ссылка осталась на диске"


def test_view_button_disabled_without_selection(app):
    """Кнопки просмотра и правки неактивны, пока ничего не выбрано."""
    import gi

    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi

    for label in ("F3 Просмотр", "F4 Править"):
        button = app.find("push button", label)
        states = button.get_state_set()
        assert not states.contains(Atspi.StateType.ENABLED), f"{label} активна без выделения"
