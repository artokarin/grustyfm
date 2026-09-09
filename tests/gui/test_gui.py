"""grustyfm's GUI tests, over AT-SPI.

Run with: pytest tests/gui/ -v
Requires a built debug binary and a real display (see driver.py).
"""

import os
import subprocess
import time

import pytest

from driver import App, C_LOCALE, keyboard_supported


NEEDS_KEYBOARD = pytest.mark.skipif(
    not keyboard_supported(),
    reason="the keyboard only works on a display of our own with no WM: "
           "env -u WAYLAND_DISPLAY xvfb-run -a dbus-run-session -- pytest tests/gui/",
)


def _previewer_installed():
    """Whether GNOME Sushi could be activated on this session bus.

    Asks for activatable names rather than running ones — Sushi is started on demand —
    and asking does not start it.
    """
    try:
        reply = subprocess.run(
            ["gdbus", "call", "--session",
             "--dest", "org.freedesktop.DBus",
             "--object-path", "/org/freedesktop/DBus",
             "--method", "org.freedesktop.DBus.ListActivatableNames"],
            capture_output=True, text=True, timeout=10, check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return False
    return "org.gnome.NautilusPreviewer" in reply.stdout


NEEDS_PREVIEWER = pytest.mark.skipif(
    not _previewer_installed(),
    reason="gnome-sushi is not installed, so there is no external previewer to hand over to",
)


@pytest.fixture
def app():
    """An application whose home directory has known contents."""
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
    """A directory holding a broken symbolic link."""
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
    """The whole path: button -> dialog -> typing -> a result on disk."""
    app.click("F7 Папка")
    dialog = app.wait_for_dialog("Создать новую папку")

    app.type_into(app.find("text", root=dialog), "новая_папка")
    app.click("Создать", root=dialog)

    app.wait_for_dialog_closed("Создать новую папку")
    assert app.exists("новая_папка"), "the folder never reached the disk"
    app.wait_for_file_in_panel("новая_папка")


def test_create_directory_cancel_does_nothing(app):
    app.click("F7 Папка")
    dialog = app.wait_for_dialog("Создать новую папку")

    app.type_into(app.find("text", root=dialog), "не_должна_появиться")
    app.click("Отмена", root=dialog)

    app.wait_for_dialog_closed("Создать новую папку")
    assert not app.exists("не_должна_появиться")


def test_empty_name_keeps_dialog_open(app):
    """An empty name must neither create a directory nor bring the application down.

    The field has to be cleared first: it comes up pre-filled with "Новая папка", so
    clicking straight through used to create that folder and close the dialog. The
    assertion below still passed, because the title list is read before the close
    reaches AT-SPI — the test proved nothing about empty names at all.
    """
    app.click("F7 Папка")
    dialog = app.wait_for_dialog("Создать новую папку")
    app.type_into(app.find("text", root=dialog), "")
    app.click("Создать", root=dialog)

    # The dialog stayed open — the input was rejected
    assert "Создать новую папку" in app.window_titles()
    assert app.proc.poll() is None, "the application crashed"
    # Nothing was created — in particular not under the name the field came filled with
    assert not app.exists("Новая папка")


@NEEDS_KEYBOARD
def test_hotkey_opens_create_dialog(app):
    """F7 must do what the toolbar button does."""
    app.press("F7")
    app.wait_for_dialog("Создать новую папку")


@NEEDS_KEYBOARD
def test_tab_switches_panel_and_selects_first_item(app):
    """Tab is caught by the window: it switches panels and selects the first item."""
    app.press("Tab")
    # The first item is "..", a directory: viewing is unavailable for it
    assert not app.selection_active()


@NEEDS_KEYBOARD
def test_arrow_keys_move_cursor(app):
    """The arrow keys walk the cursor through the list."""
    assert app.focused_row() == ".."
    app.focus_row("subdir")
    app.focus_row("alpha.txt")


@NEEDS_KEYBOARD
def test_view_button_disabled_for_directory(app):
    """Viewing is unavailable on a directory."""
    app.focus_row("subdir")
    assert not app.selection_active()


@NEEDS_KEYBOARD
def test_enter_navigates_into_directory(app):
    app.focus_row("subdir")
    app.press("Return")
    time.sleep(1.5)
    assert app.panel_files(0) == [".."], "never entered the empty subdir"


@NEEDS_KEYBOARD
def test_ctrl_h_toggles_hidden_files(app):
    """Ctrl+H proves that modifier combinations arrive at all."""
    assert ".hidden" not in app.panel_files(0)
    app.press("h", mods=["ctrl"])
    time.sleep(1)
    assert ".hidden" in app.panel_files(0), "Ctrl+H did not reveal the hidden files"


@NEEDS_KEYBOARD
def test_shortcuts_window_opens_and_lists_the_hotkeys(app):
    """Ctrl+? opens the shortcuts window, and it holds our own strings.

    The window itself is GTK's — GtkShortcutsWindow, installed as the window's help
    overlay — so what is worth asserting is the part that is ours: that the sections
    were filled in at all, and that the accelerators were handed over in a syntax GTK
    could parse. "Alt + ←" is the proof of the second: GTK produces that label from
    "<Alt>Left" itself, and prints nothing at all for a string it cannot parse.

    Note that the window is not reachable through wait_for_dialog: AT-SPI reports it as
    a nameless panel (see App.secondary_window_labels).
    """
    assert app.secondary_window_labels() == [], "a second window was open from the start"

    app.press("question", mods=["ctrl", "shift"])
    time.sleep(1.5)
    labels = app.secondary_window_labels()

    assert "Операции с файлами" in labels, f"the groups never arrived: {labels}"
    assert "Навигация" in labels
    for key in ("F2", "F5", "F8", "Tab"):
        assert key in labels, f"{key} is missing from the window: {labels}"
    assert "Копировать в противоположную панель" in labels
    # GTK renders the accelerators itself, and only if it could parse them
    assert "←" in labels, f"<Alt>Left never became a key label: {labels}"

    app.press("Escape")
    time.sleep(1)
    assert app.secondary_window_labels() == [], "the shortcuts window did not close"


@NEEDS_KEYBOARD
def test_copy_selected_file_to_other_panel(app):
    """Copying end to end: the right panel in subdir, a file from the left -> F5."""
    # The right panel -> subdir
    app.press("Tab")
    app.focus_row("subdir")
    app.press("Return")
    time.sleep(1.5)
    assert app.panel_files(1) == [".."], "the right panel never entered subdir"

    # Back to the left one, selecting the last file of the list
    app.press("Tab")
    app.focus_row("gamma.log")
    app.select_current_row()

    app.press("F5")
    dialog = app.wait_for_dialog("Копировать файлы")
    app.click("Копировать", root=dialog)
    app.wait_for_dialog_closed("Копировать файлы")

    time.sleep(2.5)
    assert os.listdir(app.path("subdir")) == ["gamma.log"], \
        f"expected gamma.log, got {os.listdir(app.path('subdir'))}"


def _copy_gamma_into_subdir(app):
    """Sets up copying gamma.log from the left panel into the right one's subdir."""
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
    """Once the copy is done, the "Закрыть" button must close the progress window.

    The button handler used to only ever set the cancellation flag, so the window,
    having relabelled itself "Закрыть", had no way of ceasing to exist.
    """
    dialog = _copy_gamma_into_subdir(app)
    app.click("Копировать", root=dialog)

    progress = app.wait_for_dialog("Копирование файлов")
    app.click("Закрыть", root=progress)
    app.wait_for_dialog_closed("Копирование файлов")


@NEEDS_KEYBOARD
def test_toolbar_buttons_are_wired(app):
    """Every button has to be pressed for real.

    The clicks are wired up in the markup (`clicked => $handle_...() swapped`) and the
    handler name is resolved at runtime — the compiler catches no typo in the .blp, and
    the button would simply stop working in silence.

    F4 is left alone: it launches an external editor. F3 comes last — its viewer window
    stays open and would shift the widget search.
    """
    # The right panel in subdir: a transfer into the same folder is refused
    app.press("Tab")
    app.focus_row("subdir")
    app.press("Return")
    time.sleep(1.5)
    app.press("Tab")

    # Only the last row yields exactly one selected file: Shift+Down extends the
    # selection downwards (see driver.select_current_row)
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

    # F8 is an AlertDialog with no title; cancel it
    app.click("F8 Удалить")
    app.click("Отмена", root=app.app_root())
    time.sleep(1)
    assert app.exists("gamma.log"), "the deletion was cancelled — the file must survive"

    # F6 carries the file away, so it comes after the dialogs
    app.click("F6 Переместить")
    assert app.find("label", "Перемещён 1 элемент") is not None
    assert app.exists("subdir", "gamma.log")

    # F3 opens the viewer window, whose title holds the full path.
    # beta.txt is the last row now, so exactly it ends up selected
    app.focus_row("beta.txt")
    app.select_current_row()
    app.click("F3 Просмотр")
    for _ in range(20):
        time.sleep(0.25)
        if any(t.startswith("Просмотр") for t in app.window_titles()):
            break
    else:
        raise AssertionError(f"F3 opened no viewer: {app.window_titles()}")


@NEEDS_KEYBOARD
def test_move_reports_result_with_toast(app):
    """When a move finishes, a summary notification is shown."""
    app.press("Tab")
    app.focus_row("subdir")
    app.press("Return")
    time.sleep(1.5)

    app.press("Tab")
    app.focus_row("gamma.log")
    app.select_current_row()
    app.press("F6")

    # find waits for it to appear, so no separate pause is needed.
    # The count is part of the text: the toast goes through ngettext, and Russian
    # picks a different form for 1, for 2-4 and for the rest.
    assert app.find("label", "Перемещён 1 элемент") is not None

    assert app.exists("subdir", "gamma.log")
    assert not app.exists("gamma.log")


@NEEDS_KEYBOARD
def test_copy_into_same_folder_is_blocked(app):
    """Both panels are open in one folder — there is nowhere to copy to.

    This used to start copying a file onto itself, which destroyed it: the target is
    opened with truncation before the source is read.
    """
    before = os.path.getsize(app.path("gamma.log"))

    app.focus_row("gamma.log")
    app.select_current_row()
    app.press("F5")

    time.sleep(1.5)
    assert app.window_titles() == [""], f"a window opened that should not have: {app.window_titles()}"
    assert os.path.getsize(app.path("gamma.log")) == before, "the file was damaged"


@NEEDS_KEYBOARD
def test_move_into_same_folder_is_blocked(app):
    """The same for F6: there is no point moving a file into its own folder."""
    app.focus_row("gamma.log")
    app.select_current_row()
    app.press("F6")

    time.sleep(1.5)
    assert app.window_titles() == [""], f"a window opened that should not have: {app.window_titles()}"
    assert app.exists("gamma.log")


@NEEDS_KEYBOARD
def test_copy_empty_file_completes(app):
    """An empty file: a size of zero is not "the size is not counted yet".

    The dialog used to stay in "Подготовка..." forever, because completion was decided
    by `copied > 0` and there was nothing to copy; the button stayed "Отменить".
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
    """The MD5 results window must not be blocked by the copy dialog.

    The progress dialog is modal, so it has to close itself — otherwise it swallows the
    input and the results cannot be reached.
    """
    dialog = _copy_gamma_into_subdir(app)

    # A GtkSwitch shows up as a "check box" and takes its name from its tooltip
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
    """A broken link is visible in the panel: metadata() does not resolve through it,
    and the entry used to be dropped from the listing in silence."""
    assert "broken.link" in app_with_link.panel_files(0)


@NEEDS_KEYBOARD
def test_broken_symlink_can_be_deleted(app_with_link):
    """Since the link is visible, it must be possible to select and delete it."""
    app = app_with_link
    app.focus_row("broken.link")
    app.select_current_row()

    app.press("F8")
    app.click("Удалить", root=app.app_root())

    time.sleep(2)
    assert not app.lexists("broken.link"), "the broken link is still on disk"


def _view_the_only_file(app):
    """Selects the single regular file in the panel and asks for it to be viewed."""
    app.focus_row("beta.txt")
    app.select_current_row()
    app.click("F3 Просмотр")


def _built_in_viewer_opened(app, timeout=5.0):
    """Whether the built-in viewer's window came up. Its title carries the path."""
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if any(title.startswith("Просмотр") for title in app.window_titles()):
            return True
        time.sleep(0.25)
    return False


# The two tests below are a pair: same file, same keys, opposite setting, opposite
# outcome. Either alone would prove much less — an assertion that no window appeared
# passes just as well when nothing was selected in the first place.

@NEEDS_KEYBOARD
def test_built_in_viewer_is_used_when_the_external_previewer_is_off():
    with App(files=["beta.txt"], settings={"use-external-previewer": "false"}) as app:
        _view_the_only_file(app)
        assert _built_in_viewer_opened(app), \
            f"F3 opened no built-in viewer: {app.window_titles()}"


@NEEDS_KEYBOARD
@NEEDS_PREVIEWER
def test_external_previewer_replaces_the_built_in_viewer():
    """With the previewer on, F3 hands the file over instead of opening the viewer.

    What Sushi then renders is Sushi's business and is not asserted on — its window is
    a nameless panel to AT-SPI, the same way GtkShortcutsWindow is.
    """
    with App(files=["beta.txt"], settings={"use-external-previewer": "true"}) as app:
        _view_the_only_file(app)
        assert not _built_in_viewer_opened(app), (
            "the external previewer is enabled, yet the built-in viewer opened: "
            f"{app.window_titles()}"
        )


def test_view_button_disabled_without_selection(app):
    """The view and edit buttons stay disabled while nothing is selected."""
    import gi

    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi

    for label in ("F3 Просмотр", "F4 Править"):
        button = app.find("push button", label)
        states = button.get_state_set()
        assert not states.contains(Atspi.StateType.ENABLED), f"{label} is enabled with nothing selected"


def test_interface_is_translated_not_hardcoded():
    """The Russian interface comes from the catalogue, not from the source.

    Started in the C locale the application must show the msgids, which are English.
    Without this, a catalogue that never loads would go unnoticed: every other test
    looks for Russian labels and would keep passing on text baked into the binary.
    """
    with App(files=["alpha.txt"], lang=C_LOCALE) as english:
        names = {node.name for node in english.find_all("push button") if node.name}
        assert "F7 Folder" in names, f"the msgids never surfaced: {sorted(names)}"
        assert "F7 Папка" not in names, "Russian text appeared in the C locale"

    with App(files=["alpha.txt"]) as russian:
        names = {node.name for node in russian.find_all("push button") if node.name}
        assert "F7 Папка" in names, f"the catalogue was not applied: {sorted(names)}"


def test_closing_the_window_is_clean():
    """Closing the window must not make GTK complain.

    Every other test ends by killing the process with SIGTERM, which skips GTK's
    teardown entirely — so nothing that happens at dispose is otherwise exercised. This
    one closes the window the way a user does, and reads the application's own output.

    It exists because of a real bug: dispose_template() unparented the window's child
    behind GtkWindow's back, and the chained-up GtkWindow dispose then freed it a
    second time, printing on every single quit:

        Gtk-CRITICAL: gtk_widget_unparent: assertion 'GTK_IS_WIDGET (widget)' failed
    """
    app = App(files=["alpha.txt"], dirs=["subdir"])
    try:
        code, output = app.close_window_gracefully()
    finally:
        app.close()

    assert code == 0, f"the application exited with {code}:\n{output}"

    # Only the application's own diagnostics count. A test session brings up portals
    # and an accessibility bus that grumble for reasons of their own.
    ours = [
        line
        for line in output.splitlines()
        if ("CRITICAL" in line or "assertion" in line or "WARNING **" in line)
        and "xdg-desktop-portal" not in line
        and "dbind-WARNING" not in line
        and "libEGL" not in line
    ]
    assert not ours, "GTK complained while shutting down:\n" + "\n".join(ours)


# === What the copy engine must not lose ===
#
# These four go through the real F5/F6 path. Each one reproduces a defect that the
# unit tests also cover at engine level; they are here because the wiring between the
# dialog, the plan and the executor is exactly where the old code lost things.


@pytest.fixture
def app_with_tree():
    """A folder holding an empty subfolder and a symbolic link.

    Both are things the old copy dropped silently: the list that drove the copy held
    files only, so an empty directory contributed nothing and a link was filtered out.
    """
    instance = App(
        files=["alpha.txt"],
        # "empty" is here rather than made later: the panels read their directory once
        # at startup, so anything created afterwards is simply not on screen.
        dirs=["tree", "tree/hollow", "dest", "empty"],
    )
    os.symlink("alpha.txt", os.path.join(instance.home, "tree", "link.txt"))
    with open(os.path.join(instance.home, "tree", "inner.txt"), "w") as f:
        f.write("inner")
    try:
        yield instance
    finally:
        instance.close()


def _copy_into_dest(app, name):
    """Points the right panel at dest and copies `name` from the left one into it."""
    app.press("Tab")
    app.focus_row("dest")
    app.press("Return")
    time.sleep(1.5)
    app.press("Tab")
    app.focus_row(name)
    app.select_current_row()
    app.press("F5")
    return app.wait_for_dialog("Копировать файлы")


@NEEDS_KEYBOARD
def test_copying_an_empty_folder_creates_it(app_with_tree):
    """F5 on an empty folder must produce that folder at the destination.

    It used to report "готово" and create nothing whatsoever: an empty directory adds
    no files to a file-only list, so there was nothing for the copy to do.
    """
    app = app_with_tree

    dialog = _copy_into_dest(app, "empty")
    app.click("Копировать", root=dialog)
    time.sleep(2.5)

    assert os.path.isdir(app.path("dest", "empty")), \
        f"dest holds {os.listdir(app.path('dest'))}"


@NEEDS_KEYBOARD
def test_copying_a_folder_keeps_links_and_empty_subfolders(app_with_tree):
    """Everything in the tree must arrive, not just its regular files."""
    app = app_with_tree

    dialog = _copy_into_dest(app, "tree")
    app.click("Копировать", root=dialog)
    time.sleep(3)

    assert app.exists("dest", "tree", "inner.txt"), "the ordinary file did not arrive"
    assert os.path.isdir(app.path("dest", "tree", "hollow")), \
        "the empty subfolder was lost"
    assert os.path.islink(app.path("dest", "tree", "link.txt")), \
        "the symbolic link was lost or turned into a copy of its target"


@NEEDS_KEYBOARD
def test_folder_conflict_offers_merging(app_with_tree):
    """A folder over a folder is a choice, not a foregone conclusion.

    "Заменить" used to mean merging silently, so there was no way to ask for the
    destination folder to actually be replaced — or to know that it would not be.
    """
    app = app_with_tree
    os.mkdir(app.path("dest", "tree"))

    dialog = _copy_into_dest(app, "tree")
    app.click("Копировать", root=dialog)

    conflict = app.wait_for_dialog("Конфликт при копировании")
    assert app.find("push button", "Слить", root=conflict) is not None
    assert app.find("push button", "Заменить", root=conflict) is not None


@pytest.fixture
def app_with_link_in_the_way():
    """A destination folder whose "alpha.txt" is a broken symbolic link."""
    instance = App(
        files=["alpha.txt"],
        dirs=["dest"],
        links={"dest/alpha.txt": "/nonexistent_target_12345"},
    )
    try:
        yield instance
    finally:
        instance.close()


@NEEDS_KEYBOARD
def test_moving_onto_a_broken_link_asks_first(app_with_link_in_the_way):
    """A broken link occupies its name, so F6 onto it is a conflict.

    Path::exists() resolves the link, so a broken one looked like a free name and
    fs::rename() replaced it without a word.
    """
    app = app_with_link_in_the_way

    app.press("Tab")
    app.focus_row("dest")
    app.press("Return")
    time.sleep(1.5)
    app.press("Tab")
    app.focus_row("alpha.txt")
    app.select_current_row()
    app.press("F6")

    app.wait_for_dialog("Конфликт при перемещении")
