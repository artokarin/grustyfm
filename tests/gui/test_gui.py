# SPDX-License-Identifier: GPL-3.0-or-later

"""grustyfm's GUI tests, over AT-SPI.

Run with: pytest tests/gui/ -v
Requires a built debug binary and a real display (see driver.py).

A test waits for what it expects — `_wait_until`, `App.enter`, `wait_for_dialog` — and not
for a time. A pause is left only where what is checked is that nothing happened: Enter
deleted nothing, a cancelled copy wrote nothing more. There is nothing to wait for then but
the time it would have taken.
"""

import contextlib
import gettext
import io
import os
import shutil
import signal
import stat
import subprocess
import tempfile
import time
import urllib.parse

import pytest

from disks import two_sticks
from display import kind as display_kind
from driver import (
    App, DIALOG_DEPTH, GLib, MENU_DEPTH, POPOVER_DEPTH, REPO_ROOT, SEARCH_RUNNING, TEST_DATA_HOME, Timeout,
    build_real_locale, complaints, gone, gvfs_dir, has_action, keyboard_supported, role_of,
    tokens_without_a_desktop_file, trash_isolated, widget_points_supported,
)


# The wastebasket is gvfsd-trash's (`trash:///`), and it shows the tests' own only under the
# wrappers, which give the bus a data folder of its own — and only while no mounted disk has
# a trash of its own, which it would list, and a test emptying the wastebasket would empty.
NEEDS_TEST_TRASH = pytest.mark.skipif(
    not trash_isolated(),
    reason="the wastebasket would not be the tests' alone: run under tests/gui/wayland-session.sh "
           "or tests/gui/x11-session.sh, with no disk mounted that has a trash of its own",
)


NEEDS_KEYBOARD = pytest.mark.skipif(
    not keyboard_supported(),
    reason="the keyboard only works on a display of the tests' own: "
           "tests/gui/wayland-session.sh or tests/gui/x11-session.sh",
)


def _previewer_can_run():
    """Whether GNOME Sushi can actually start on this session bus.

    Being installed is not enough, so this really activates it rather than asking for
    activatable names. Sushi is a GTK application of somebody else's, and on a display
    with no Wayland socket it dies on startup with "Can't create a GtkStyleContext
    without a display connection" — measured under Xvfb with a runtime directory of our
    own, which is exactly what the archive tests need. Activation is cheap and Sushi
    exits when idle.
    """
    try:
        return subprocess.run(
            ["gdbus", "call", "--session",
             "--dest", "org.gnome.NautilusPreviewer",
             "--object-path", "/org/gnome/NautilusPreviewer",
             "--method", "org.freedesktop.DBus.Peer.Ping"],
            capture_output=True, text=True, timeout=30, check=False,
        ).returncode == 0
    except (OSError, subprocess.SubprocessError):
        return False


NEEDS_PREVIEWER = pytest.mark.skipif(
    not _previewer_can_run(),
    reason="GNOME Sushi cannot start here — either it is not installed, or this display "
           "has no Wayland socket for it (which is the case under a runtime directory of "
           "our own, the one the archive tests need)",
)


@pytest.fixture
def app(request):
    """An application whose home directory has known contents — its copies held to a pace
    for a test marked `copies_slowly`."""
    instance = App(
        files=["alpha.txt", "beta.txt", "gamma.log", ".hidden"],
        dirs=["subdir"],
        copy_limit=getattr(request.function, "copy_limit", None),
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


def _languages():
    """The languages there are catalogues for, by po/LINGUAS."""
    with open(os.path.join(REPO_ROOT, "po", "LINGUAS")) as listed:
        lines = [line.partition("#")[0].strip() for line in listed]
    return [line for line in lines if line]


def _catalogue(language):
    """What po/<language>.po says, compiled as the build compiles it."""
    compiled = subprocess.run(
        ["msgfmt", "--output-file=-", os.path.join(REPO_ROOT, "po", f"{language}.po")],
        capture_output=True, check=True,
    ).stdout
    return gettext.GNUTranslations(io.BytesIO(compiled))


@pytest.fixture(scope="session")
def a_real_locale(tmp_path_factory):
    """A folder with a locale of the tests' own in it, for `App(real_locale=…)`."""
    folder = str(tmp_path_factory.mktemp("locale"))
    if not build_real_locale(folder):
        pytest.skip("no locale could be built: on Ubuntu their sources are in the package `locales`")
    return folder


def test_window_opens(app):
    assert len(app.window_titles()) == 1


def test_panels_show_directory_contents(app):
    names = app.panel_files(0)
    assert {"alpha.txt", "beta.txt", "gamma.log", "subdir"} <= set(names)


def test_both_panels_start_in_home(app):
    assert set(app.panel_files(0)) == set(app.panel_files(1))


def test_toolbar_buttons_present(app):
    for label in [
        "F2 Rename",
        "F3 View",
        "F4 Edit",
        "F5 Copy",
        "F6 Move",
        "F7 Folder",
        "F8 Delete",
    ]:
        assert app.find("push button", label) is not None


def test_create_directory(app):
    """The whole path: button -> dialog -> typing -> a result on disk."""
    app.click("F7 Folder")
    dialog = app.wait_for_dialog("Create a new folder")

    # A name past ASCII, as most of the world's are.
    app.type_into(app.find("text", root=dialog), "новая_папка")
    app.click("Create", root=dialog)

    app.wait_for_dialog_closed("Create a new folder")
    assert app.exists("новая_папка"), "the folder never reached the disk"
    app.wait_for_file_in_panel("новая_папка")


def test_create_directory_cancel_does_nothing(app):
    app.click("F7 Folder")
    dialog = app.wait_for_dialog("Create a new folder")

    app.type_into(app.find("text", root=dialog), "must_not_appear")
    app.click("Cancel", root=dialog)

    app.wait_for_dialog_closed("Create a new folder")
    assert not app.exists("must_not_appear")


def test_empty_name_keeps_dialog_open(app):
    """An empty name greys Create and says why, and nothing is created — in particular not
    under the name the field came filled with, "New folder", which clicking straight
    through once created."""
    app.click("F7 Folder")
    dialog = app.wait_for_dialog("Create a new folder")
    app.type_into(app.find("text", root=dialog), "")
    _verdict_says(app, dialog, "The name cannot be empty")
    assert not _sensitive(app.find("push button", "Create", root=dialog))

    assert "Create a new folder" in app.window_titles()
    assert app.proc.poll() is None, "the application crashed"
    assert not app.exists("New folder")


def test_a_name_taken_greys_f7_and_the_line_under_it_says_so():
    """The folder has the name already: the line under the field says so as it comes up —
    the name offered first is taken here — and Create is grey, until another is typed. It
    used to be a second dialog, after the button."""
    with App(dirs=["New folder"]) as app:
        app.click("F7 Folder")
        dialog = app.wait_for_dialog("Create a new folder")
        _verdict_says(app, dialog, '"New folder" is already in this folder')
        assert not _sensitive(app.find("push button", "Create", root=dialog))

        app.type_into(app.find("text", root=dialog), "another")
        _wait_until(
            lambda: _sensitive(app.find("push button", "Create", root=dialog)),
            "a free name left Create grey",
        )
        app.click("Create", root=dialog)
        _wait_until(lambda: app.exists("another"), "the folder was never created")


@NEEDS_KEYBOARD
def test_a_name_taken_greys_f2_but_its_own_name_does_not():
    with App(files=["a.txt", "b.txt"]) as app:
        app.focus_row("a.txt")
        app.press("F2")
        dialog = app.wait_for_dialog("Rename the file")
        field = app.find("text", root=dialog)
        app.type_into(field, "b.txt")
        _verdict_says(app, dialog, '"b.txt" is already in this folder')
        assert not _sensitive(app.find("push button", "Rename", root=dialog))

        app.type_into(field, "a.txt")
        _wait_until(
            lambda: _sensitive(app.find("push button", "Rename", root=dialog)),
            "its own name greyed Rename",
        )
        app.press("Escape")
        app.wait_for_dialog_closed("Rename the file")
        assert app.exists("a.txt") and app.exists("b.txt")


@NEEDS_KEYBOARD
def test_hotkey_opens_create_dialog(app):
    """F7 must do what the toolbar button does."""
    app.press("F7")
    app.wait_for_dialog("Create a new folder")


@NEEDS_KEYBOARD
def test_tab_switches_panel_and_each_keeps_its_cursor_and_marks(app):
    """Tab is caught by the window: it switches panels, and only the keyboard moves — each
    panel keeps where its cursor is and what is marked in it, as in Total Commander."""
    app.focus_row("alpha.txt")
    app.mark_current_row()
    app.press("Tab")
    # The right panel's cursor is on "..", a directory: viewing is unavailable for it
    _wait_until(lambda: app.focused_row() == "..", "the right panel never got the keyboard")
    assert not app.selection_active()
    assert app.marked_rows(0) == ["alpha.txt"]
    app.press("Tab")
    _wait_until(lambda: app.focused_row() == "beta.txt", "the left panel's cursor moved")
    assert app.marked_rows(0) == ["alpha.txt"]
    assert app.selection_active()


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
    app.enter("subdir")
    assert app.panel_files(0) == [".."], "never entered the empty subdir"


@NEEDS_KEYBOARD
def test_the_volumes_dropdown_names_where_the_panel_is(app):
    """The dropdown follows the panel instead of keeping whatever was picked last.

    Picking a volume is not testable — the dropdown takes no AT-SPI action and its
    popover never appears in the tree — but what it *says* is, and that is what went
    wrong: the selection was set by a pick and by nothing else, so the button named a
    volume the panel had long since left.

    The walk out of the temporary home lands in /tmp, which belongs to no volume of its
    own: `is_system_mount` drops everything under /tmp, so the answer there is the
    filesystem root on any machine.
    """
    assert app.volume_label() == "Home folder"

    app.enter("subdir")
    assert app.volume_label() == "Home folder", "a subdirectory is on the same volume"

    for _ in range(2):
        app.enter("..")
    assert app.volume_label() == "Filesystem root"

    # The other panel stayed at home and its dropdown says so
    assert app.volume_label(1) == "Home folder"


# The disks are disks.py's under the wrappers alone; anywhere else a pick mounts a real one.
NEEDS_TEST_DISKS = pytest.mark.skipif(
    TEST_DATA_HOME is None,
    reason="the disks here are the machine's own. Run under tests/gui/wayland-session.sh or "
           "x11-session.sh, which put sticks of the tests' own in their place",
)


@NEEDS_KEYBOARD
@NEEDS_TEST_DISKS
def test_a_stick_picked_among_the_volumes_is_mounted_and_opened():
    """Nothing tested it while the disks were the machine's own, and a change that brought the
    application down as any disk was mounted from the dropdown passed every test there was."""
    with two_sticks() as sticks, App(files=["alpha.txt"]) as app:
        app.pick_volume("End", "Up")
        _wait_until(lambda: sticks.asked() == ["one"], "the stick was never asked to be mounted")
        assert app.panel_path(0) == app.home, "gone before there was anywhere to go"

        sticks.mount("one")
        _wait_for_path(app, sticks.folder("one"))
        app.wait_for_file_in_panel("on-one.txt")
        assert app.volume_label() == sticks.label


@NEEDS_KEYBOARD
@NEEDS_TEST_DISKS
def test_of_two_sticks_named_alike_the_one_picked_last_is_opened():
    """Two sticks without labels, of one size, have one name. The second, picked while the first
    was being mounted, was taken for the first: never mounted, and the panel went to the first."""
    with two_sticks() as sticks, App(files=["alpha.txt"]) as app:
        app.pick_volume("End", "Up")
        _wait_until(lambda: sticks.asked() == ["one"], "the first was never asked to be mounted")
        app.pick_volume("End")
        _wait_until(lambda: sticks.asked() == ["one", "two"], "the second was taken for the first")

        sticks.mount("one")
        time.sleep(0.5)
        assert app.panel_path(0) == app.home, "the panel went to the one no longer wanted"
        sticks.mount("two")
        _wait_for_path(app, sticks.folder("two"))
        app.wait_for_file_in_panel("on-two.txt")
        assert app.volume_label() == sticks.label


@NEEDS_KEYBOARD
def test_ctrl_h_toggles_hidden_files(app):
    """Ctrl+H proves that modifier combinations arrive at all."""
    assert ".hidden" not in app.panel_files(0)
    app.press("h", mods=["ctrl"])
    _wait_until(lambda: ".hidden" in app.panel_files(0), "Ctrl+H did not reveal the hidden files")


@NEEDS_KEYBOARD
def test_f10_opens_the_main_menu_and_escape_gives_the_keyboard_back(app):
    """GNOME's key for it, and Total Commander's; the button said nothing of itself, and a
    screen reader called it by nothing."""
    button = app.find("toggle button", "Main menu")
    assert button.get_description() == "Main menu (F10)"
    app.focus_row("beta.txt")
    assert app.menu_texts() == []
    app.press("F10")
    _wait_until(lambda: "About GrustyFM" in app.menu_texts(), "F10 opened no menu")
    app.press("Escape")
    _wait_until(lambda: app.menu_texts() == [], "the menu stayed")
    _wait_until(lambda: app.focused_row() == "beta.txt", "the keyboard stayed on the button")

    # A dialog opened from the menu keeps the keyboard, and the list has it after.
    app.press("F10")
    _wait_until(lambda: "About GrustyFM" in app.menu_texts(), "F10 opened no menu")
    app.press("Down", times=2)
    app.press("Return")
    dialog = app.wait_for_dialog("Mark by Pattern")
    field = app.find("text", root=dialog)
    app.press("a")
    _wait_until(lambda: app.field_text(field).endswith("a"), f"in the field: {app.field_text(field)!r}")
    app.press("Escape")
    _wait_until(lambda: app.focused_row() == "beta.txt", "the keyboard did not come back")


@NEEDS_KEYBOARD
def test_a_panels_menu_closed_gives_the_keyboard_back_to_its_list():
    """It stayed on the menu's button, and the arrows went from button to button."""
    with App(files=["alpha.txt", "beta.txt"], bookmarks=[("file:///usr", "Programs")]) as app:
        for opened in (
            lambda: app.CONNECT_ITEM in app.open_network_menu(),
            lambda: app.open_bookmarks_menu("Programs"),
        ):
            app.focus_row("beta.txt")
            assert opened()
            assert app.focused_row() is None, "the menu did not take the keyboard"
            app.press("Escape")
            _wait_until(
                lambda: app.focused_row() == "beta.txt", "the keyboard stayed on the button"
            )


@NEEDS_KEYBOARD
def test_shortcuts_window_opens_and_lists_the_hotkeys(app):
    """Ctrl+? opens the shortcuts window, and it holds our own strings; closed, it opens
    again — it is built each time and destroyed on closing, never kept hidden.

    The window itself is GTK's — GtkShortcutsWindow — so what is worth asserting is the
    part that is ours: that the sections
    were filled in at all, and that the accelerators were handed over in a syntax GTK
    could parse. "Alt + ←" is the proof of the second: GTK produces that label from
    "<Alt>Left" itself, and prints nothing at all for a string it cannot parse.

    Note that the window is not reachable through wait_for_dialog: AT-SPI reports it as
    a nameless panel (see App.secondary_window_labels).
    """
    assert app.secondary_window_labels() == [], "a second window was open from the start"

    app.press("question", mods=["ctrl", "shift"])
    _wait_until(lambda: app.secondary_window_labels(), "the shortcuts window never opened")
    labels = app.secondary_window_labels()

    assert "File operations" in labels, f"the groups never arrived: {labels}"
    assert "Navigation" in labels
    for key in ("F2", "F5", "F8", "Tab"):
        assert key in labels, f"{key} is missing from the window: {labels}"
    assert "To the opposite panel; with Shift, at once, without the dialog" in labels
    assert "Sorting" in labels and "By date, by size" in labels
    assert "Search" in labels and "Find files" in labels
    assert "Marks" in labels and "Mark all, unmark all" in labels
    assert "Mark by pattern, unmark, invert" in labels
    assert "Main menu, shortcuts" in labels
    # One page: the switcher of pages shows its numbers as labels.
    assert "2" not in labels, "the window has a second page"
    # GTK renders the accelerators itself, and only if it could parse them
    assert "←" in labels, f"<Alt>Left never became a key label: {labels}"

    app.press("Escape")
    _wait_until(lambda: app.secondary_window_labels() == [], "the shortcuts window did not close")

    app.press("question", mods=["ctrl", "shift"])
    _wait_until(
        lambda: "Navigation" in app.secondary_window_labels(), "the window did not open again"
    )
    app.press("Escape")
    _wait_until(
        lambda: app.secondary_window_labels() == [], "the shortcuts window did not close again"
    )


@NEEDS_KEYBOARD
def test_escape_closes_every_window():
    """A question of libadwaita's closes by Escape by itself; F5's, F6's and the links' dialogs,
    the question about a name taken, the viewer and the history did not, and looked as if they
    had hung. Three more are looked at where their tests open them: the MD5 results', the
    checksums' and that of the permissions of a folder's contents."""
    with App(files={"a.txt": "one", "subdir/a.txt": "another"}, dirs=["subdir"]) as app:
        app.press("Tab")
        app.enter("subdir")
        app.press("Tab")
        app.focus_row("a.txt")

        def by_menu(item):
            app.open_context_menu()
            app.click_menu_item(item)

        def by_network_menu():
            app.open_network_menu(0)
            app.click_network_item(App.CONNECT_ITEM)

        def copied():
            app.press("F5", mods=["shift"])

        for what, opened, title in [
            ("F5's dialog", lambda: app.press("F5"), "Copy files"),
            ("F6's dialog", lambda: app.press("F6"), "Move files"),
            ("a symbolic link's dialog", lambda: by_menu(SYMLINK_ITEM), SYMLINK_TITLE),
            ("a hard link's dialog", lambda: by_menu(HARD_LINK_ITEM), HARD_LINK_TITLE),
            ("the question about a name taken", copied, FILE_THERE),
            ("the connection to a server", by_network_menu, "Connect to a server"),
            ("the viewer", lambda: app.press("F3"), f"View - {app.path('a.txt')}"),
            ("the history", lambda: app.activate_action("history"), "History"),
            ("the preferences", lambda: app.activate_action("preferences"), "Preferences"),
            # Its title is GTK's own, by the version.
            ("the window about the program", lambda: app.activate_action("about"), None),
        ]:
            opened()
            if title:
                app.wait_for_dialog(title)
            else:
                _wait_until(lambda: len(app.window_titles()) == 2, f"{what} never opened")
                time.sleep(0.5)
            app.press("Escape")
            _wait_until(
                lambda: app.window_titles() == [""],
                f"Escape did not close {what}: {app.window_titles()}",
            )
        assert open(app.path("subdir", "a.txt")).read() == "another", "Escape replaced the file"
        assert app.focused_row() == "a.txt", "the list lost the keyboard"


@NEEDS_KEYBOARD
def test_copy_selected_file_to_other_panel(app):
    """Copying end to end: the right panel in subdir, a file from the left -> F5."""
    # The right panel -> subdir
    app.press("Tab")
    app.enter("subdir")
    assert app.panel_files(1) == [".."], "the right panel never entered subdir"

    # Back to the left one, selecting the last file of the list
    app.press("Tab")
    app.focus_row("gamma.log")

    app.press("F5")
    dialog = app.wait_for_dialog("Copy files")
    app.click("Copy", root=dialog)
    app.wait_for_dialog_closed("Copy files")

    _wait_until(
        lambda: os.listdir(app.path("subdir")) == ["gamma.log"],
        f"expected gamma.log, got {os.listdir(app.path('subdir'))}",
    )


# The question about something of the same name there already: its heading is its window's name.
FILE_THERE = "The file already exists"
FOLDER_THERE = "The folder already exists"


def _confirm_move(app):
    """Answers F6's dialog with its button, as Enter would."""
    dialog = app.wait_for_dialog("Move files")
    app.click("Move", root=dialog)
    app.wait_for_dialog_closed("Move files")


def _gamma_bound_for_subdir(app):
    """The right panel in subdir, the left one's cursor on gamma.log."""
    app.press("Tab")
    app.enter("subdir")
    app.press("Tab")
    app.focus_row("gamma.log")


def _copy_gamma_into_subdir(app):
    """Sets up copying gamma.log from the left panel into the right one's subdir."""
    _gamma_bound_for_subdir(app)
    app.press("F5")
    return app.wait_for_dialog("Copy files")


@NEEDS_KEYBOARD
def test_shift_f5_copies_without_the_dialog(app):
    """With the dialog's defaults: the copy cannot arrive while the dialog waits."""
    _gamma_bound_for_subdir(app)
    app.press("F5", mods=["shift"])
    _wait_for_copy_to_close_itself(app)
    assert "Copy files" not in app.window_titles()
    _wait_until(lambda: app.panel_files(1) == ["..", "gamma.log"], f"the panel has {app.panel_files(1)}")


@NEEDS_KEYBOARD
def test_shift_f5_still_asks_about_a_name_taken(app):
    """The question about a conflict is not the dialog's: without it a copy would replace."""
    with open(app.path("subdir", "gamma.log"), "w") as handle:
        handle.write("already there")
    _gamma_bound_for_subdir(app)
    app.press("F5", mods=["shift"])
    app.wait_for_dialog(FILE_THERE)
    app.close_dialog_gracefully(FILE_THERE)
    app.wait_for_dialog_closed(FILE_THERE)
    time.sleep(1)
    assert open(app.path("subdir", "gamma.log")).read() == "already there"


@NEEDS_KEYBOARD
def test_with_the_setting_f5_copies_at_once_and_shift_f5_opens_the_dialog():
    with App(
        files=["alpha.txt", "beta.txt", "gamma.log"],
        dirs=["subdir"],
        settings={"copy-at-once": "true"},
    ) as app:
        _gamma_bound_for_subdir(app)
        app.press("F5")
        _wait_for_copy_to_close_itself(app)
        assert "Copy files" not in app.window_titles()

        app.press("Home")
        app.focus_row("beta.txt")
        app.press("F5", mods=["shift"])
        dialog = app.wait_for_dialog("Copy files")
        app.click("Cancel", root=dialog)
        app.wait_for_dialog_closed("Copy files")
        assert not app.exists("subdir", "beta.txt")


# F5 and F6 alike: their dialogs, the keys and clicks that skip them, the settings that
# turn that round, and what says so.
TRANSFERS = {
    "copy": {
        "button": "F5 Copy",
        "key": "F5",
        "setting": "copy-at-once",
        "dialog": "Copy files",
        "menu": "Copy to the other panel",
        "plain": "Copy the file (F5)",
        "verb": "Copy",
        "noun": "copy",
    },
    "move": {
        "button": "F6 Move",
        "key": "F6",
        "setting": "move-at-once",
        "dialog": "Move files",
        "menu": "Move to the other panel",
        "plain": "Move the file (F6)",
        "verb": "Move",
        "noun": "move",
    },
}


def _menu_items_starting(app, prefix):
    """The items of the open menu whose text begins with `prefix`."""
    return [item.text for item in app.menu_items() if item.text.startswith(prefix)]


@NEEDS_KEYBOARD
@pytest.mark.parametrize("kind", TRANSFERS)
def test_the_menus_item_promises_the_dialog_only_while_its_key_opens_one(app, kind):
    """The ellipsis says a dialog comes first: with the setting none does."""
    transfer = TRANSFERS[kind]
    app.focus_row("alpha.txt")
    app.open_context_menu()
    assert _menu_items_starting(app, transfer["menu"]) == [transfer["menu"] + "…"]
    app.press("Escape")

    app.set_setting(transfer["setting"], "true")
    time.sleep(0.5)
    app.open_context_menu()
    assert _menu_items_starting(app, transfer["menu"]) == [transfer["menu"]]
    app.press("Escape")


@NEEDS_KEYBOARD
@pytest.mark.parametrize("kind", TRANSFERS)
def test_the_buttons_tooltip_says_what_shift_does_and_follows_the_setting(app, kind):
    transfer = TRANSFERS[kind]
    verb, key = transfer["verb"], transfer["key"]
    button = app.find("push button", transfer["button"])
    assert button.get_description() == transfer["plain"]
    with app.hold(["shift"]):
        _wait_until(
            lambda: button.get_description() == f"{verb} at once, without the dialog (Shift+{key})",
            "the tooltip did not follow Shift",
        )
    _wait_until(lambda: button.get_description() == transfer["plain"], "the tooltip stayed")

    app.set_setting(transfer["setting"], "true")
    _wait_until(
        lambda: button.get_description() == f"{verb} at once, without the dialog ({key})",
        f"the tooltip did not follow the setting: {button.get_description()!r}",
    )
    with app.hold(["shift"]):
        _wait_until(
            lambda: button.get_description() == f"Open the {transfer['noun']} dialog (Shift+{key})",
            "the tooltip did not follow Shift with the setting on",
        )


@NEEDS_KEYBOARD
@pytest.mark.skipif(not widget_points_supported(), reason="a button's place on the screen is not known here")
@pytest.mark.parametrize("kind", TRANSFERS)
@pytest.mark.parametrize("modifier", ["shift", "ctrl"])
def test_a_click_on_the_button_with_a_modifier_skips_the_dialog(app, kind, modifier):
    transfer = TRANSFERS[kind]
    _gamma_bound_for_subdir(app)
    point = app.widget_point(app.find("push button", transfer["button"]))
    app.mouse_click(point)
    dialog = app.wait_for_dialog(transfer["dialog"])
    app.click("Cancel", root=dialog)
    app.wait_for_dialog_closed(transfer["dialog"])
    assert not app.exists("subdir", "gamma.log")

    app.mouse_click(point, mods=[modifier])
    _wait_until(lambda: app.exists("subdir", "gamma.log"), "nothing arrived")
    assert transfer["dialog"] not in app.window_titles()
    assert app.exists("gamma.log") == (kind == "copy")


# The options of the F5 and F6 dialogs, and why the second is greyed where it is.
CHECKSUMS = "Verify checksums after copying (MD5)"
DIRECT_WRITE = "Write directly to the disk, bypassing the cache"
RENAMED_ONLY = "Not needed here: on one disk the files are only renamed"


@NEEDS_KEYBOARD
def test_f6_asks_first_and_shift_f6_moves_at_once(app):
    """The dialog offers a move only what applies to it: no MD5, no choice about links —
    and on one disk, where a move only renames, writing past the cache greyed."""
    _gamma_bound_for_subdir(app)
    app.press("F6")
    dialog = app.wait_for_dialog("Move files")
    assert app.find("label", 'Move the file "gamma.log" to:', root=dialog)
    _unfold_options(app, dialog, "Move options")
    assert _options(app, dialog) == ["Move in the background", DIRECT_WRITE]
    assert not app.find_all("combo box", root=dialog, depth=DIALOG_DEPTH), "links are asked about"
    assert app.find("label", RENAMED_ONLY, root=dialog, depth=DIALOG_DEPTH)
    assert not _sensitive(_option(app, dialog, DIRECT_WRITE))
    app.click("Cancel", root=dialog)
    app.wait_for_dialog_closed("Move files")
    time.sleep(1)
    assert app.exists("gamma.log") and not app.exists("subdir", "gamma.log")

    app.press("F6", mods=["shift"])
    _wait_until(lambda: app.exists("subdir", "gamma.log"), "Shift+F6 moved nothing")
    assert not app.exists("gamma.log")
    assert "Move files" not in app.window_titles()
    assert app.find("label", "1 item moved")


@NEEDS_KEYBOARD
def test_shift_f6_still_asks_about_a_name_taken(app):
    with open(app.path("subdir", "gamma.log"), "w") as handle:
        handle.write("already there")
    _gamma_bound_for_subdir(app)
    app.press("F6", mods=["shift"])
    app.wait_for_dialog(FILE_THERE)
    app.close_dialog_gracefully(FILE_THERE)
    app.wait_for_dialog_closed(FILE_THERE)
    time.sleep(1)
    assert open(app.path("subdir", "gamma.log")).read() == "already there"
    assert app.exists("gamma.log")


@NEEDS_KEYBOARD
def test_with_the_setting_f6_moves_at_once_and_shift_f6_opens_the_dialog():
    with App(
        files=["alpha.txt", "beta.txt", "gamma.log"],
        dirs=["subdir"],
        settings={"move-at-once": "true"},
    ) as app:
        _gamma_bound_for_subdir(app)
        app.press("F6")
        _wait_until(lambda: app.exists("subdir", "gamma.log"), "F6 moved nothing")
        assert "Move files" not in app.window_titles()

        app.press("Home")
        app.focus_row("beta.txt")
        app.press("F6", mods=["shift"])
        dialog = app.wait_for_dialog("Move files")
        app.click("Cancel", root=dialog)
        app.wait_for_dialog_closed("Move files")
        assert app.exists("beta.txt")


@NEEDS_KEYBOARD
@pytest.mark.skipif(not os.path.isdir("/dev/shm"), reason="no /dev/shm here")
def test_a_move_onto_another_disk_can_write_past_the_cache():
    """From /dev/shm, a tmpfs, into the home: the move copies, so the switch is there to
    be turned on, and the file comes out whole — its size no whole number of sectors."""
    content = bytes(range(256)) * 20000 + b"tail"
    shm = tempfile.mkdtemp(dir="/dev/shm", prefix="grustyfm-test-")
    try:
        with open(os.path.join(shm, "big.bin"), "wb") as fh:
            fh.write(content)
        with App() as app:
            app.go_to(shm)
            app.wait_for_file_in_panel("big.bin")
            app.focus_row("big.bin")
            app.press("F6")
            dialog = app.wait_for_dialog("Move files")
            _unfold_options(app, dialog, "Move options")
            assert _sensitive(_option(app, dialog, DIRECT_WRITE))
            _flip_option(app, dialog, DIRECT_WRITE)
            app.click("Move", root=dialog)
            _wait_until(lambda: not os.path.exists(os.path.join(shm, "big.bin")), "the source stayed")
            with open(app.path("big.bin"), "rb") as fh:
                assert fh.read() == content
    finally:
        shutil.rmtree(shm, ignore_errors=True)


@NEEDS_KEYBOARD
@pytest.mark.skipif(not os.path.isdir("/dev/shm"), reason="no /dev/shm here")
def test_a_move_cancelled_says_not_everything_was_moved():
    """A move onto another disk copies, and stopped its window said "Not everything was copied" —
    the copy's words. A sparse 3 GB file costs nothing in /dev/shm, and the pace keeps the
    move going until it is stopped."""
    shm = tempfile.mkdtemp(dir="/dev/shm", prefix="grustyfm-test-")
    try:
        with open(os.path.join(shm, "big.bin"), "wb") as fh:
            fh.truncate(BIG)
        with App(settings=IN_FRONT, copy_limit=COPY_LIMIT) as app:
            app.go_to(shm)
            app.wait_for_file_in_panel("big.bin")
            app.focus_row("big.bin")
            app.press("F6")
            dialog = app.wait_for_dialog("Move files")
            app.type_into(_destination_field(app, dialog), app.home)
            app.click("Move", root=dialog)
            title = 'Moving "big.bin"'
            window = app.wait_for_dialog(title)
            app.click("Pause", root=window)
            app.close_dialog_gracefully(title)
            question = app.wait_for_dialog("Cancel the move?")
            app.click("Cancel the Move", root=question)
            window = app.wait_for_dialog(title)
            app.find("label", "Cancelled. Not everything was moved.", root=window, timeout=15)
            app.close_dialog_gracefully(title)
            app.wait_for_dialog_closed(title)
            assert os.path.exists(os.path.join(shm, "big.bin")), "the source went"
    finally:
        shutil.rmtree(shm, ignore_errors=True)


@NEEDS_KEYBOARD
@pytest.mark.skipif(not os.path.isdir("/dev/shm"), reason="no /dev/shm here")
def test_what_a_cancelled_move_has_copied_is_said_and_undone():
    """A folder on its way to another disk, stopped halfway: the part of it that is there used
    to stay with nothing said, and Ctrl+Z went on to the operation before."""
    shm = tempfile.mkdtemp(dir="/dev/shm", prefix="grustyfm-test-")
    try:
        os.mkdir(os.path.join(shm, "photos"))
        with open(os.path.join(shm, "photos", "big.bin"), "wb") as fh:
            fh.truncate(BIG)
        with App(copy_limit=COPY_LIMIT) as app:
            app.go_to(shm)
            app.wait_for_file_in_panel("photos")
            app.focus_row("photos")
            app.press("F6")
            dialog = app.wait_for_dialog("Move files")
            app.type_into(_destination_field(app, dialog), app.home)
            app.click("Move", root=dialog)
            app.click_operation("Pause", 'Moving "photos"')
            app.click_operation("Cancel the operation", 'Moving "photos"')
            said = ('"photos" was not moved: only a part of it was copied, and the original is untouched')
            app.find("label", said)
            assert os.path.isdir(app.path("photos"))
            app.press("z", mods=["ctrl"])
            _wait_until(lambda: not app.exists("photos"), "Ctrl+Z left the part there")
            assert os.path.getsize(os.path.join(shm, "photos", "big.bin")) == BIG
    finally:
        shutil.rmtree(shm, ignore_errors=True)


# What cannot be read, asked about by the operation as it comes to it.

CLOSED = {"files": ["tree/a.txt", "tree/closed.txt", "tree/z.txt", "zz.txt"], "dirs": ["to"],
          "modes": {"tree/closed.txt": 0o000}}
CLOSED_QUESTION = '"closed.txt" could not be read'


def _bound_for_to(app, *names):
    """The right panel in "to", and `names` marked in the left one."""
    app.press("Tab")
    app.enter("to")
    app.press("Tab")
    for name in names:
        app.focus_row(name)
        app.mark_current_row()


def _texts(app, window):
    """Everything a dialog says, the rows of a list in it included."""
    return [label.get_name() for label in app.find_all("label", root=window, depth=POPOVER_DEPTH)]


@NEEDS_KEYBOARD
def test_a_file_that_cannot_be_read_is_skipped_and_listed_at_the_end():
    """F5 used to stop at it, and what came after it was not copied."""
    with App(**CLOSED) as app:
        _bound_for_to(app, "tree", "zz.txt")
        app.press("F5")
        app.click("Copy", root=app.wait_for_dialog("Copy files"))
        question = app.wait_for_dialog(CLOSED_QUESTION)
        said = "\n".join(_texts(app, question))
        assert f"{app.path('tree', 'closed.txt')}: no permission to read it" in said, said
        app.click("Skip", root=question)

        listed = app.wait_for_dialog("Not everything was copied")
        said = _texts(app, listed)
        assert "1 item was skipped: it could not be read." in said, said
        assert {"tree/closed.txt", "no permission to read it"} <= set(said), said
        app.press("Escape")
        app.wait_for_dialog_closed("Not everything was copied")
        assert sorted(os.listdir(app.path("to", "tree"))) == ["a.txt", "z.txt"]
        assert app.exists("to", "zz.txt")
        # What came whole comes off the marks, and the folder does not.
        _wait_until(lambda: app.marked_rows() == ["tree"], f"marked: {app.marked_rows()}")


@NEEDS_KEYBOARD
def test_escape_at_what_cannot_be_read_stops_the_copy():
    """No consent to go on without it: the copy ends there, and what it made stays."""
    with App(**CLOSED) as app:
        _bound_for_to(app, "tree", "zz.txt")
        app.press("F5")
        app.click("Copy", root=app.wait_for_dialog("Copy files"))
        app.wait_for_dialog(CLOSED_QUESTION)
        app.press("Escape")
        app.wait_for_dialog_closed(CLOSED_QUESTION)
        app.wait_for_operations_done()
        assert os.listdir(app.path("to", "tree")) == ["a.txt"]
        assert not app.exists("to", "zz.txt")
        assert app.window_titles() == [""], app.window_titles()


@NEEDS_KEYBOARD
@pytest.mark.skipif(not os.path.isdir("/dev/shm"), reason="no /dev/shm here")
def test_what_a_move_cannot_read_stays_where_it_was():
    """All of them skipped by one answer, and none of them gone."""
    shm = tempfile.mkdtemp(dir="/dev/shm", prefix="grustyfm-test-")
    try:
        os.mkdir(os.path.join(shm, "photos"))
        for name in ["a.jpg", "b.jpg", "c.jpg"]:
            with open(os.path.join(shm, "photos", name), "w", encoding="utf-8") as fh:
                fh.write(name)
        for name in ["a.jpg", "c.jpg"]:
            os.chmod(os.path.join(shm, "photos", name), 0o000)
        with App() as app:
            app.go_to(shm)
            app.wait_for_file_in_panel("photos")
            app.focus_row("photos")
            app.press("F6")
            dialog = app.wait_for_dialog("Move files")
            app.type_into(_destination_field(app, dialog), app.home)
            app.click("Move", root=dialog)
            question = app.wait_for_dialog('"a.jpg" could not be read')
            app.click("Skip All", root=question)
            listed = app.wait_for_dialog("Not everything was moved")
            said = _texts(app, listed)
            assert "2 items were skipped and stay where they were: they could not be read." in said, said
            assert {"photos/a.jpg", "photos/c.jpg"} <= set(said), said
            assert sorted(os.listdir(os.path.join(shm, "photos"))) == ["a.jpg", "c.jpg"]
            assert os.listdir(app.path("photos")) == ["b.jpg"]
    finally:
        shutil.rmtree(shm, ignore_errors=True)


@NEEDS_KEYBOARD
def test_the_question_waits_for_another_dialog_to_close():
    """It comes unbidden: over a name being typed, the keys meant for that would answer it."""
    size = 8 * 1024 ** 2
    with App(**CLOSED, copy_limit=1) as app:
        # Eight seconds of copying before the file that cannot be read.
        with open(app.path("tree", "a.txt"), "wb") as handle:
            handle.truncate(size)
        _bound_for_to(app, "tree")
        app.press("F5")
        app.click("Copy", root=app.wait_for_dialog("Copy files"))
        app.wait_for_dialog_closed("Copy files")
        _wait_until(lambda: app.focused_row() is not None, "the list has no keyboard")
        app.press("F7")
        dialog = app.wait_for_dialog("Create a new folder")
        _wait_until(lambda: app.exists("to", "tree", "a.txt")
                    and os.path.getsize(app.path("to", "tree", "a.txt")) == size,
                    "the first file was not copied", timeout=20)
        time.sleep(1)
        assert CLOSED_QUESTION not in app.window_titles(), "it came over the dialog"
        assert not app.exists("to", "tree", "closed.txt")
        app.type_into(app.find("text", root=dialog), "made meanwhile")
        app.press("Return")
        _wait_until(lambda: app.exists("made meanwhile"), "F7 made nothing")
        app.click("Skip", root=app.wait_for_dialog(CLOSED_QUESTION))
        app.wait_for_dialog("Not everything was copied")
        assert app.exists("to", "tree", "z.txt")


@NEEDS_KEYBOARD
def test_the_question_comes_over_the_operations_own_window():
    """That window is modal: under it the question could not be answered."""
    with App(**CLOSED, settings=IN_FRONT, copy_limit=1) as app:
        with open(app.path("tree", "a.txt"), "wb") as handle:
            handle.truncate(3 * 1024 ** 2)
        _bound_for_to(app, "tree")
        app.press("F5")
        app.click("Copy", root=app.wait_for_dialog("Copy files"))
        window = app.wait_for_dialog('Copying "tree"')
        app.wait_for_dialog(CLOSED_QUESTION)
        app.find("label", "Waiting for your answer", root=window)
        app.press("Return")
        app.wait_for_dialog_closed(CLOSED_QUESTION)
        app.wait_for_dialog_closed('Copying "tree"')
        app.wait_for_dialog("Not everything was copied")
        assert app.exists("to", "tree", "z.txt")


def _wait_for_copy_to_close_itself_as(app, name, timeout=30):
    """Like _wait_for_copy_to_close_itself, for a file other than gamma.log."""
    end = time.monotonic() + timeout
    while not app.exists("subdir", name):
        assert time.monotonic() < end, "the copy never arrived"
        time.sleep(0.1)
    app.wait_for_operations_done()


def _wait_for_copy_to_close_itself(app, timeout=30):
    """The copy lands, and then it is over.

    In that order: waiting for the operations alone passes at once if the copy has not
    begun yet.
    """
    end = time.monotonic() + timeout
    while not app.exists("subdir", "gamma.log"):
        assert time.monotonic() < end, "the copy never arrived"
        time.sleep(0.1)
    app.wait_for_operations_done()


@NEEDS_KEYBOARD
def test_a_copy_in_the_background_opens_no_window(app):
    """When it is done nothing stands between the user and the next keystroke."""
    dialog = _copy_gamma_into_subdir(app)
    app.click("Copy", root=dialog)

    _wait_for_copy_to_close_itself(app)
    assert app.window_titles() == [""], f"a window stayed open: {app.window_titles()}"


@NEEDS_KEYBOARD
def test_the_window_of_a_copy_goes_by_itself_when_it_is_done():
    """By default a copy has its window, and no test had seen one of those through to the end:
    each was sent to the background or stopped."""
    with App(files=APP_FILES, dirs=["subdir"], settings=IN_FRONT, copy_limit=50) as app:
        with open(app.path("gamma.log"), "wb") as handle:
            handle.truncate(150_000_000)
        app.click("Copy", root=_copy_gamma_into_subdir(app))
        app.wait_for_dialog(GAMMA_COPY)
        app.wait_for_dialog_closed(GAMMA_COPY, timeout=20)
        assert os.path.getsize(app.path("subdir", "gamma.log")) == 150_000_000
        assert app.window_titles() == [""], f"a window stayed open: {app.window_titles()}"
        _wait_until(lambda: app.focused_row() is not None, "the keyboard did not come back to the list")


# The pace a test's copy is held to when it has to be still going as the test pauses it.
# Unheld, a 3 GB copy into tmpfs is over in a second and a half, and a pause sent through
# AT-SPI arrives about a second in: with no change to the code, the tests of pausing failed
# five times in eight one day (after D-Bus was updated). At this pace the copy takes six
# seconds, and what is written before the pause — into /tmp, which is memory — is half a
# gigabyte rather than nearly two.
COPY_LIMIT = 500


def copies_slowly(test):
    """Marks a test whose copy must still be going when it looks: its application's copies
    are held to COPY_LIMIT megabytes a second — the `app` fixture reads the mark."""
    test.copy_limit = COPY_LIMIT
    return test


def _bytes_written(app):
    """How much of gamma.log has reached subdir so far.

    A new file is written under its own name from the first byte (the semantics of
    g_file_replace), so the copy in progress is the destination itself.
    """
    path = app.path("subdir", "gamma.log")
    return os.path.getsize(path) if os.path.exists(path) else 0


@NEEDS_KEYBOARD
@copies_slowly
def test_pausing_a_copy_holds_it_and_resuming_finishes_it(app):
    """"Pause" really stops the worker, and "Resume" lets it finish.

    The source is sparse, so it costs no disk to make and reads as fast as memory; 3 GB
    at COPY_LIMIT is what keeps the copy running long enough for the click to land in the
    middle of it.
    Held means held: nothing more reaches the destination for a whole second.
    """
    size = 3 * 1024 ** 3
    with open(app.path("gamma.log"), "wb") as f:
        f.truncate(size)

    dialog = _copy_gamma_into_subdir(app)
    app.click("Copy", root=dialog)
    # The list's button comes up half a second into the copy.
    app.click_operation("Pause", 'Copying "gamma.log"')

    # One block may still be on its way when the click lands.
    time.sleep(0.5)
    before = _bytes_written(app)
    time.sleep(1.0)
    assert _bytes_written(app) == before, "the copy kept writing while paused"
    assert before < size, "the copy was over before the pause landed"
    assert app.operations_button().get_description().endswith("% done")

    app.click_operation("Resume", 'Copying "gamma.log"')
    # The file has been there since the first byte, so it is the operations that say when
    # the copy is over — and 3 GB take a while on a disk that is busy with something else.
    app.wait_for_operations_done(timeout=90)
    assert os.path.getsize(app.path("subdir", "gamma.log")) == size


# Operations in the background. A copy or a move opens no window: it goes into a queue
# and runs on its own thread, shown by the header bar's button and the list it opens
# (`App.click_operation`). The big file is sparse, so making it costs no disk and reading
# it is as fast as memory; each copy of it is held to COPY_LIMIT (`copies_slowly`) and
# paused at once, so that it stays going and writes little.

BIG = 3 * 1024 ** 3
GAMMA_COPY = 'Copying "gamma.log"'
GAMMA_MOVE = 'Moving "gamma.log"'


def _big_copy_paused(app):
    """Starts copying a 3 GB gamma.log into subdir, pauses it, and gives the keyboard back
    to the list."""
    with open(app.path("gamma.log"), "wb") as handle:
        handle.truncate(BIG)
    dialog = _copy_gamma_into_subdir(app)
    app.click("Copy", root=dialog)
    app.click_operation("Pause", GAMMA_COPY)
    app.press("Escape")
    _wait_until(lambda: app.focused_row() is not None, "the keyboard did not come back to the list")


def _finish_big_copy(app):
    app.click_operation("Resume", GAMMA_COPY)
    app.press("Escape")
    app.wait_for_operations_done(timeout=90)
    assert os.path.getsize(app.path("subdir", "gamma.log")) == BIG


@NEEDS_KEYBOARD
@copies_slowly
def test_a_copy_goes_on_in_the_background_and_the_panels_stay_usable(app):
    """No window stands in the way while a copy goes on: F7 makes a folder meanwhile,
    and the copy ends whole."""
    _big_copy_paused(app)
    assert app.window_titles() == [""], f"a window opened: {app.window_titles()}"
    app.press("Tab")
    app.press("F7")
    dialog = app.wait_for_dialog("Create a new folder")
    app.type_into(app.find("text", root=dialog), "made meanwhile")
    app.click("Create", root=dialog)
    _wait_until(lambda: app.exists("subdir", "made meanwhile"), "F7 did nothing while the copy went on")
    _finish_big_copy(app)


@NEEDS_KEYBOARD
@copies_slowly
def test_details_bring_the_copy_back_in_front(app):
    """"Details" brings the copy back in front, in the very window it has there: with
    the button that sends it to the background again, and an X that asks. It was two
    windows once, which behaved two ways."""
    _big_copy_paused(app)
    app.click_operation("Details", GAMMA_COPY)
    window = app.wait_for_dialog(GAMMA_COPY)
    assert app.find("push button", "Resume", root=window)
    assert app.find("push button", "Copy in the Background", root=window)
    app.close_dialog_gracefully(GAMMA_COPY)
    question = app.wait_for_dialog("Cancel the copy?")
    app.click("Go On in the Background", root=question)
    app.wait_for_dialog_closed(GAMMA_COPY)

    app.click_operation("Details", GAMMA_COPY)
    window = app.wait_for_dialog(GAMMA_COPY)
    app.click("Copy in the Background", root=window)
    app.wait_for_dialog_closed(GAMMA_COPY)
    _finish_big_copy(app)


@NEEDS_KEYBOARD
@copies_slowly
def test_a_second_copy_onto_the_same_disk_waits_its_turn(app):
    """Copies onto one disk take turns, and "Start now" starts one out of turn."""
    _big_copy_paused(app)
    app.press("Home")
    app.focus_row("alpha.txt")
    app.press("F5")
    dialog = app.wait_for_dialog("Copy files")
    app.click("Copy", root=dialog)

    alpha = 'Copying "alpha.txt"'
    app.open_operations()
    _wait_until(
        lambda: f"Start now: {alpha}" in app.operation_buttons(),
        f"the second copy is not waiting: {app.operation_buttons()}",
    )
    assert app.find("label", "Waiting: the disk is busy", root=app.app_root(), depth=POPOVER_DEPTH)
    time.sleep(1)
    assert not app.exists("subdir", "alpha.txt"), "the second copy did not wait"

    app.click_operation("Start now", alpha)
    _wait_until(lambda: app.exists("subdir", "alpha.txt"), "Start now started nothing")
    _finish_big_copy(app)


@NEEDS_KEYBOARD
def test_of_two_copies_answered_about_one_file_the_second_leaves_the_first():
    """Two cards copied one after the other onto a busy disk, each holding a photo.jpg, and
    "Replace" answered twice about the one there. The answers are about that file: the
    first replaces it, and the second, finding the first one's photo in its place, leaves it
    alone and says so. The second used to go over it, whatever it was."""
    files = {
        "gamma.log": "",
        "one/photo.jpg": "card one",
        "two/photo.jpg": "card two",
        "subdir/photo.jpg": "old",
    }
    with App(files=files, copy_limit=COPY_LIMIT) as app:
        _big_copy_paused(app)
        for card in ("one", "two"):
            app.enter(card)
            app.focus_row("photo.jpg")
            app.press("F5")
            dialog = app.wait_for_dialog("Copy files")
            app.click("Copy", root=dialog)
            app.click("Replace", root=app.wait_for_dialog(FILE_THERE))
            app.wait_for_dialog_closed(FILE_THERE)
            app.enter("..")
        with open(app.path("subdir", "photo.jpg")) as handle:
            assert handle.read() == "old", "a copy did not wait its turn"

        _finish_big_copy(app)
        said = app.wait_for_dialog("Not everything was copied")
        assert any(
            (label.get_name() or "").startswith('"photo.jpg" in the target folder changed after the question')
            for label in app.find_all("label", root=said, depth=DIALOG_DEPTH)
        ), "nothing said why the second photo was not copied"
        with open(app.path("subdir", "photo.jpg")) as handle:
            assert handle.read() == "card one", "the second card's photo went over the first's"


@NEEDS_KEYBOARD
def test_a_copy_stopped_on_the_second_folder_puts_back_only_that_one():
    """F5 of two folders with "Replace" for both, stopped on the second: the first is the
    new one, whole, and the second the old one. Both used to be moved aside at the start,
    and both put back at a stop, over whatever was in their places by then."""
    files = {
        "a/new.txt": "new",
        "big/gamma.log": "",
        "subdir/a/old.txt": "old",
        "subdir/big/old.txt": "old",
    }
    with App(files=files, copy_limit=COPY_LIMIT) as app:
        with open(app.path("big", "gamma.log"), "wb") as handle:
            handle.truncate(BIG)
        _right_panel_into_subdir(app)
        app.focus_row("a")
        app.mark_current_row()
        app.mark_current_row()
        app.press("F5")
        dialog = app.wait_for_dialog("Copy files")
        app.click("Copy", root=dialog)
        app.click("Replace all folders", root=app.wait_for_dialog(FOLDER_THERE))
        copy = "Copying 2 items"
        app.click_operation("Pause", copy)
        _wait_until(lambda: app.exists("subdir", "big", "gamma.log"), "the second folder was not begun")
        app.click_operation("Cancel the operation", copy)
        app.wait_for_operations_done()

        assert sorted(os.listdir(app.path("subdir"))) == ["a", "big"], "something was left beside"
        assert os.listdir(app.path("subdir", "a")) == ["new.txt"], "the first folder was put back"
        assert os.listdir(app.path("subdir", "big")) == ["old.txt"], "the second was not"


@NEEDS_KEYBOARD
def test_a_move_asks_everything_first_and_then_moves(app):
    """Both names are taken: both questions come before anything moves, then the move
    goes on its own and says how it went."""
    for name in ("alpha.txt", "beta.txt"):
        with open(app.path("subdir", name), "w") as handle:
            handle.write("old")
    _right_panel_into_subdir(app)
    app.focus_row("alpha.txt")
    app.mark_current_row()
    app.mark_current_row()
    app.press("F6")
    dialog = app.wait_for_dialog("Move files")
    app.click("Move", root=dialog)

    conflict = app.wait_for_dialog(FILE_THERE)
    app.click("Replace", root=conflict)
    time.sleep(1)
    assert app.exists("alpha.txt"), "the first moved before the second was asked about"
    assert open(app.path("subdir", "alpha.txt")).read() == "old"

    conflict = app.wait_for_dialog(FILE_THERE)
    app.click("Replace", root=conflict)
    _wait_until(
        lambda: not app.exists("alpha.txt") and not app.exists("beta.txt"),
        "the move never happened",
    )
    assert open(app.path("subdir", "alpha.txt")).read() != "old"
    assert app.find("label", "2 items moved")


@NEEDS_KEYBOARD
@copies_slowly
def test_closing_the_window_while_a_copy_goes_on_asks_first(app):
    """"Do Not Close" keeps the window, and the copy."""
    _big_copy_paused(app)
    app.request_close()
    question = app.wait_for_dialog("File operations are still going on")
    app.click("Do Not Close", root=question)
    app.wait_for_dialog_closed("File operations are still going on")
    time.sleep(0.5)
    assert app.proc.poll() is None, "the application went"
    _finish_big_copy(app)


@NEEDS_KEYBOARD
@copies_slowly
def test_stopping_the_operations_closes_the_window_cleanly(app):
    """"Stop and Close" stops the copy, lets it take away what it was writing, and only
    then lets the window go — quietly, as a plain close does."""
    _big_copy_paused(app)
    app.request_close()
    question = app.wait_for_dialog("File operations are still going on")
    app.click("Stop and Close", root=question)
    code, output = app.wait_for_exit()
    assert code == 0, f"the application exited with {code}:\n{output}"
    leftovers = os.listdir(app.path("subdir"))
    assert leftovers == [], f"a stopped copy left something behind: {leftovers}"
    ours = complaints(output)
    assert not ours, "GTK complained while shutting down:\n" + "\n".join(ours)


@NEEDS_KEYBOARD
def test_stopping_stays_on_a_folder_it_could_not_put_back():
    """"Stop and Close" waits for each operation to clean up, and closes once they all
    have — unless one could not put back the folder it was replacing: then the window
    stays, the list saying where the folder is. It used to close after five seconds
    whatever was left, the old folder hidden under a name of ours and nothing said."""
    with App(files={"big/gamma.log": "", "subdir/big/old.txt": "old"}, copy_limit=COPY_LIMIT) as app:
        with open(app.path("big", "gamma.log"), "wb") as handle:
            handle.truncate(BIG)
        app.press("Tab")
        app.focus_row("subdir")
        app.press("Return")
        _wait_for_path(app, app.path("subdir"), side=1)
        app.press("Tab")
        app.focus_row("big")
        app.press("F5")
        dialog = app.wait_for_dialog("Copy files")
        app.click("Copy", root=dialog)
        conflict = app.wait_for_dialog(FOLDER_THERE)
        app.click("Replace", root=conflict)
        app.click_operation("Pause", 'Copying "big"')
        app.press("Escape")
        _wait_until(lambda: app.focused_row() is not None, "the keyboard did not come back to the list")

        # Nothing can be renamed in subdir from now on: neither the unfinished copy out of
        # the way, nor the old folder back.
        os.chmod(app.path("subdir"), 0o555)
        try:
            app.request_close()
            question = app.wait_for_dialog("File operations are still going on")
            app.click("Stop and Close", root=question)
            _wait_until(
                lambda: app.operations_button() is not None
                and app.operations_button().get_description() == "An operation failed",
                "the stopped copy did not say it could not put the folder back",
            )
            time.sleep(1)
            assert app.proc.poll() is None, "the window closed over a folder it could not put back"
            assert any(
                (label.get_name() or "").startswith(f'The folder "{app.path("subdir", "big")}" could not be put back')
                for label in app.find_all("label", root=app.app_root(), depth=POPOVER_DEPTH)
            ), "nothing said where the old folder is"
        finally:
            os.chmod(app.path("subdir"), 0o755)


@NEEDS_KEYBOARD
def test_a_failed_copy_stays_in_the_list_until_removed(app):
    """A copy into a folder it may not write to fails: a toast says so, and the list keeps
    it, with the reason, until it is taken off."""
    # Made read-only once the cursor has walked: the change is a change in the folder the
    # panels show, whose watch reads subdir's row again a moment later — under the walking
    # cursor, which then went past it (seen once, in a full Wayland run).
    _gamma_bound_for_subdir(app)
    os.chmod(app.path("subdir"), 0o555)
    try:
        app.press("F5")
        dialog = app.wait_for_dialog("Copy files")
        app.click("Copy", root=dialog)
        app.find("label", root=app.main_window(), timeout=10)
        _wait_until(
            lambda: any(
                (label.get_name() or "").startswith("Copying failed")
                for label in app.find_all("label", depth=POPOVER_DEPTH)
            ),
            "no toast said the copy failed",
        )
        _wait_until(
            lambda: (app.operations_button() is not None
                     and app.operations_button().get_description() == "An operation failed"),
            "the button does not say an operation failed",
        )
        app.click_operation("Remove from the list", GAMMA_COPY)
        _wait_until(lambda: app.operations_button() is None, "the button stayed after the failure went")
    finally:
        os.chmod(app.path("subdir"), 0o755)


@NEEDS_KEYBOARD
@copies_slowly
def test_the_dock_hears_how_far_the_copy_is(app):
    """The progress goes to the dock as Unity's LauncherEntry signal, for the desktop file
    named after the application, and is taken down at the end. The signature is checked
    too: PyGObject's `unpack` opens a boxed `v` as well, the dock's `deep_unpack` does not,
    and a `(sv)` passed this test while the dock showed nothing."""
    import gi
    gi.require_version("Gio", "2.0")
    from gi.repository import Gio, GLib

    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    heard = []
    signatures = set()

    def heard_one(*args):
        signatures.add(args[-1].get_type_string())
        heard.append(args[-1].unpack())

    bus.signal_subscribe(
        None, "com.canonical.Unity.LauncherEntry", "Update", None, None,
        Gio.DBusSignalFlags.NONE, heard_one,
    )

    def hear(what, condition):
        for _ in range(200):
            GLib.MainContext.default().iteration(False)
            if any(condition(properties) for _, properties in heard):
                return
            time.sleep(0.05)
        raise AssertionError(f"the dock never heard {what}: {heard}")

    _big_copy_paused(app)
    hear("the progress", lambda properties: properties.get("progress-visible") is True)
    _finish_big_copy(app)
    hear("the end", lambda properties: properties.get("progress-visible") is False)
    assert {uri for uri, _ in heard} == {"application://io.github.artokarin.GrustyFM.desktop"}
    assert signatures == {"(sa{sv})"}, signatures


# The window in front: what a copy or a move shows unless it is sent to the background —
# their default, though the driver pins the background on for the tests above. Modal, with
# a button that sends the operation to the background, and an X that asks.

IN_FRONT = {"copy-in-background": "false", "move-in-background": "false"}
APP_FILES = ["alpha.txt", "beta.txt", "gamma.log"]


def _big_copy_in_front(app):
    """Starts copying a 3 GB gamma.log into subdir with its window, and pauses it there."""
    with open(app.path("gamma.log"), "wb") as handle:
        handle.truncate(BIG)
    dialog = _copy_gamma_into_subdir(app)
    app.click("Copy", root=dialog)
    window = app.wait_for_dialog(GAMMA_COPY)
    app.click("Pause", root=window)
    return window


@NEEDS_KEYBOARD
def test_a_copy_shows_its_window_and_goes_to_the_background_from_it():
    """By default a copy has its window, as it always had; "Copy in the background" lets the
    window go and the copy on, in the operations' list."""
    with App(files=APP_FILES, dirs=["subdir"], settings=IN_FRONT, copy_limit=COPY_LIMIT) as app:
        window = _big_copy_in_front(app)
        app.click("Copy in the Background", root=window)
        app.wait_for_dialog_closed(GAMMA_COPY)
        assert app.operations_button() is not None, "the copy is nowhere to be seen"
        _finish_big_copy(app)


@NEEDS_KEYBOARD
def test_closing_the_window_in_front_asks_what_is_meant():
    """Its X asks: "Do Not Cancel" keeps the window and the copy, "Go On in the Background" lets
    the window go and the copy on."""
    with App(files=APP_FILES, dirs=["subdir"], settings=IN_FRONT, copy_limit=COPY_LIMIT) as app:
        _big_copy_in_front(app)
        app.close_dialog_gracefully(GAMMA_COPY)
        question = app.wait_for_dialog("Cancel the copy?")
        app.click("Do Not Cancel", root=question)
        app.wait_for_dialog_closed("Cancel the copy?")
        assert GAMMA_COPY in app.window_titles(), "the window went with the question"

        app.close_dialog_gracefully(GAMMA_COPY)
        question = app.wait_for_dialog("Cancel the copy?")
        app.click("Go On in the Background", root=question)
        app.wait_for_dialog_closed(GAMMA_COPY)
        _finish_big_copy(app)


@NEEDS_KEYBOARD
def test_cancelling_from_the_question_stops_the_copy():
    """"Cancel the Copy" stops it; the window stays to say so, and nothing is left in
    the destination."""
    with App(files=APP_FILES, dirs=["subdir"], settings=IN_FRONT, copy_limit=COPY_LIMIT) as app:
        _big_copy_in_front(app)
        app.close_dialog_gracefully(GAMMA_COPY)
        question = app.wait_for_dialog("Cancel the copy?")
        app.click("Cancel the Copy", root=question)
        window = app.wait_for_dialog(GAMMA_COPY)
        # Waited for before closing: stopped, the window closes without asking. Not by
        # its "Close" — on Wayland the window draws its own title bar, whose X is named so
        # too, there from the start.
        app.find("label", "Cancelled. Not everything was copied.", root=window, timeout=15)
        app.close_dialog_gracefully(GAMMA_COPY)
        app.wait_for_dialog_closed(GAMMA_COPY)
        leftovers = os.listdir(app.path("subdir"))
        assert leftovers == [], f"a cancelled copy left something behind: {leftovers}"


@NEEDS_KEYBOARD
def test_the_dialogs_switch_sends_one_copy_to_the_background():
    """The switch starts where the setting is, and sends this copy alone to the
    background: no window, and the setting as it was."""
    with App(files=APP_FILES, dirs=["subdir"], settings=IN_FRONT, copy_limit=COPY_LIMIT) as app:
        with open(app.path("gamma.log"), "wb") as handle:
            handle.truncate(BIG)
        dialog = _copy_gamma_into_subdir(app)
        _unfold_options(app, dialog, "Copy options")
        switch = _option(app, dialog, "Copy in the background")
        assert not _has_state(switch, "CHECKED"), "the switch did not start where the setting is"
        _flip_option(app, dialog, "Copy in the background")
        app.click("Copy", root=dialog)
        app.click_operation("Pause", GAMMA_COPY)
        time.sleep(0.7)
        assert GAMMA_COPY not in app.window_titles(), "the copy showed its window"
        assert app.get_setting("copy-in-background") == "false"
        app.press("Escape")
        _finish_big_copy(app)


@NEEDS_KEYBOARD
def test_the_dialogs_switch_starts_on_where_the_setting_is_on(app):
    dialog = _copy_gamma_into_subdir(app)
    _unfold_options(app, dialog, "Copy options")
    assert _has_state(_option(app, dialog, "Copy in the background"), "CHECKED")


@NEEDS_KEYBOARD
def test_a_move_that_only_renames_flashes_no_window():
    """A move within one disk is over in a moment: its window would come and go."""
    with App(files=APP_FILES, dirs=["subdir"], settings=IN_FRONT) as app:
        _gamma_bound_for_subdir(app)
        app.press("F6", mods=["shift"])
        # Looked for all the while, and for a second more: a window that flashed was gone by then.
        begun, moved = time.monotonic(), None
        while moved is None or time.monotonic() < moved + 1:
            titles = app.window_titles()
            assert titles == [""], f"a window came up: {titles}"
            if moved is None and app.exists("subdir", "gamma.log"):
                moved = time.monotonic()
            assert moved or time.monotonic() < begun + 10, "Shift+F6 moved nothing"


@NEEDS_KEYBOARD
def test_the_preferences_say_what_is_chosen():
    """The first choice of a list as well: its row had none written under the title until another
    was made, on both libadwaitas."""
    with App(files=["a.txt"]) as app:
        app.activate_action("preferences")
        assert _property(app, "Preferences", "Dropping files") == "Copy"
        app.press("Escape")
        app.wait_for_dialog_closed("Preferences")
        _open_list_preferences(app)
        picking = _property(app, "Preferences", "Picking files")
        assert picking == "Marks, as in Total Commander and Midnight Commander"


@NEEDS_KEYBOARD
def test_the_preferences_choose_whether_operations_run_in_the_background():
    with App(files=["a.txt"], settings=IN_FRONT) as app:
        app.activate_action("preferences")
        window = app.wait_for_dialog("Preferences")
        switches = {"Copy in the background": "copy-in-background", "Move in the background": "move-in-background"}
        for title, key in switches.items():
            app.find("check box", title, root=window, depth=40).do_action(0)
            _wait_until(lambda: app.get_setting(key) == "true", f"{key} did not follow its switch")


@NEEDS_KEYBOARD
def test_copying_past_the_cache_produces_the_same_file(app):
    """The "past the cache" switch reaches the engine, and the copy still comes out whole.

    The size is not a whole number of sectors, so the last block goes through the path
    that leaves O_DIRECT before writing the tail — an unaligned write under O_DIRECT is
    refused by the kernel, and the copy would fail rather than come out short.
    """
    content = bytes(range(256)) * 20000 + b"tail"
    with open(app.path("gamma.log"), "wb") as f:
        f.write(content)

    dialog = _copy_gamma_into_subdir(app)
    _unfold_options(app, dialog, "Copy options")
    _flip_option(app, dialog, DIRECT_WRITE)
    app.click("Copy", root=dialog)

    _wait_for_copy_to_close_itself(app)
    with open(app.path("subdir", "gamma.log"), "rb") as f:
        assert f.read() == content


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
    app.enter("subdir")
    app.press("Tab")

    # Nothing is marked, so the buttons act on the row under the cursor
    app.focus_row("gamma.log")

    for label, title in [
        ("F2 Rename", "Rename the file"),
        ("F5 Copy", "Copy files"),
        ("F7 Folder", "Create a new folder"),
    ]:
        app.click(label)
        app.click("Cancel", root=app.wait_for_dialog(title))
        app.wait_for_dialog_closed(title)

    # F8 is an AlertDialog with no title; cancel it
    app.click("F8 Delete")
    app.click("Cancel", root=app.app_root())
    time.sleep(1)
    assert app.exists("gamma.log"), "the deletion was cancelled — the file must survive"

    # F6 carries the file away, so it comes after the dialogs
    app.click("F6 Move")
    _confirm_move(app)
    assert app.find("label", "1 item moved") is not None
    assert app.exists("subdir", "gamma.log")

    # F3 opens the viewer window, whose title holds the full path.
    app.focus_row("beta.txt")
    app.click("F3 View")
    for _ in range(20):
        time.sleep(0.25)
        if any(t.startswith("View") for t in app.window_titles()):
            break
    else:
        raise AssertionError(f"F3 opened no viewer: {app.window_titles()}")


@NEEDS_KEYBOARD
def test_refreshing_keeps_the_marks_and_the_cursor(app):
    """The panel's refresh button reads the folder again and leaves what was picked: the
    marks and the cursor stay, and the keyboard stays in the list — the button takes no
    focus — so the arrows go on from the same row.

    Where a widget's place is known (Wayland) the button is clicked with the mouse, which
    is what could take the keyboard; elsewhere it is pressed over AT-SPI.
    """
    assert app.refresh_button(1) is not None
    app.press("Home")
    app.focus_row("alpha.txt")
    app.mark_current_row()
    app.focus_row("gamma.log")

    button = app.refresh_button(0)
    if widget_points_supported():
        app.mouse_click(app.widget_point(button))
    else:
        assert button.do_action(0)
    # A refresh that keeps everything shows nothing to wait for: the time its reading takes.
    time.sleep(1)

    assert app.marked_rows(0) == ["alpha.txt"]
    assert app.focused_row() == "gamma.log"
    app.press("Up")
    assert app.focused_row() == "beta.txt", "the keyboard left the list"


@NEEDS_KEYBOARD
def test_move_reports_result_with_toast(app):
    """When a move finishes, a summary notification is shown."""
    app.press("Tab")
    app.enter("subdir")

    app.press("Tab")
    app.focus_row("gamma.log")
    app.press("F6")
    _confirm_move(app)

    # find waits for it to appear, so no separate pause is needed.
    # The count is part of the text: the toast goes through ngettext, and Russian
    # picks a different form for 1, for 2-4 and for the rest.
    assert app.find("label", "1 item moved") is not None
    assert app.find("push button", "Undo", depth=POPOVER_DEPTH) is not None

    assert app.exists("subdir", "gamma.log")
    assert not app.exists("gamma.log")


def _unfold_options(app, dialog, heading):
    """Opens the options of an F5 or F6 dialog, folded away until asked for: a button named
    by its heading, with an `activate` action."""
    app.find("push button", heading, root=dialog, depth=DIALOG_DEPTH).do_action(0)
    _wait_until(lambda: _options(app, dialog), "the options did not unfold")


def _options(app, dialog):
    """The switches an F5, F6 or link dialog shows, by their titles."""
    boxes = app.find_all("check box", root=dialog, depth=DIALOG_DEPTH)
    # The row and the box in it are both one on GTK 4.22, under the same name.
    return list(dict.fromkeys(box.get_name() for box in boxes))


def _option(app, dialog, title):
    """The row of one of those switches, which carries its state: greyed, it says so, and the
    box in it does not."""
    for role in ("list item", "check box"):
        for row in app.find_all(role, root=dialog, depth=DIALOG_DEPTH):
            if row.get_name() == title:
                return row
    raise AssertionError(f"no option {title!r} among {_options(app, dialog)}")


def _flip_option(app, dialog, title):
    app.find("check box", title, root=dialog, depth=DIALOG_DEPTH).do_action(0)


def _destination_field(app, dialog):
    """The path an F5 or F6 dialog puts things in: its only text field."""
    return app.find("text", root=dialog, depth=DIALOG_DEPTH)


def _verdict_says(app, dialog, text):
    """Waits for the line under the path to say `text`."""
    _wait_until(
        lambda: any(
            label.get_name() == text
            for label in app.find_all("label", root=dialog, depth=DIALOG_DEPTH)
        ),
        f"the line under the path never said {text!r}",
    )


@NEEDS_KEYBOARD
def test_copy_into_same_folder_waits_for_another_name(app):
    """Both panels are open in one folder: the dialog says so and will not copy — the file
    onto itself was zeroed once, opened with truncation before it was read — until a new
    name makes it a copy beside the original, as Total Commander's Shift+F5 does."""
    before = open(app.path("gamma.log"), "rb").read()

    app.focus_row("gamma.log")
    app.press("F5")
    dialog = app.wait_for_dialog("Copy files")
    _verdict_says(app, dialog, "The source and the target are the same folder")
    assert not _sensitive(app.find("push button", "Copy", root=dialog))

    app.type_into(_destination_field(app, dialog), app.path("gamma-copy.log"))
    _verdict_says(app, dialog, 'Under the name "gamma-copy.log"')
    _wait_until(lambda: _sensitive(app.find("push button", "Copy", root=dialog)), "still greyed")
    app.click("Copy", root=dialog)

    _wait_until(lambda: app.exists("gamma-copy.log"), "no copy beside it")
    app.wait_for_operations_done()
    assert open(app.path("gamma.log"), "rb").read() == before, "the file was damaged"
    assert open(app.path("gamma-copy.log"), "rb").read() == before


@NEEDS_KEYBOARD
def test_a_copy_that_could_not_begin_can_be_tried_again():
    """The folder could not be made — or the server not reached: the button stayed grey after
    it, and only a change of the path brought it back, whatever had been put right meanwhile."""
    with App(files=["gamma.log"], dirs=["locked"], modes={"locked": 0o555}) as app:
        app.focus_row("gamma.log")
        app.press("F5")
        dialog = app.wait_for_dialog("Copy files")
        app.type_into(_destination_field(app, dialog), app.path("locked", "new") + "/")
        button = app.find("push button", "Copy", root=dialog)
        _wait_until(lambda: _sensitive(button), "the folder still to be made was refused")
        app.click("Copy", root=dialog)
        _wait_until(lambda: any(
            (label.get_name() or "").startswith("Could not make the folder")
            for label in app.find_all("label", root=dialog)
        ), "nothing said that the folder was not made")

        os.chmod(app.path("locked"), 0o755)
        _wait_until(lambda: _sensitive(button), "the button stayed grey")
        app.click("Copy", root=dialog)
        _wait_until(lambda: app.exists("locked", "new", "gamma.log"), "no copy the second time")


@NEEDS_KEYBOARD
def test_shift_f5_into_the_same_folder_is_refused_with_a_toast(app):
    """Without the dialog there is no path to put right: the old toast says why."""
    app.focus_row("gamma.log")
    app.press("F5", mods=["shift"])
    assert app.find("label", "The source and the target are the same folder")
    assert app.window_titles() == [""], f"a window opened that should not have: {app.window_titles()}"


@NEEDS_KEYBOARD
def test_move_into_same_folder_renames_it_once_named(app):
    """For F6 the same: refused as it stands, a rename in place under a new name."""
    app.focus_row("gamma.log")
    app.press("F6")
    dialog = app.wait_for_dialog("Move files")
    _verdict_says(app, dialog, "The source and the target are the same folder")
    assert not _sensitive(app.find("push button", "Move", root=dialog))

    app.type_into(_destination_field(app, dialog), app.path("gamma-2.log"))
    _verdict_says(app, dialog, 'Under the name "gamma-2.log"')
    _wait_until(lambda: _sensitive(app.find("push button", "Move", root=dialog)), "still greyed")
    app.click("Move", root=dialog)

    _wait_until(lambda: app.exists("gamma-2.log"), "nothing was renamed")
    assert not app.exists("gamma.log")


@NEEDS_KEYBOARD
def test_a_folder_typed_with_a_slash_is_made_and_copied_into(app):
    """Relative to the panel the files go to, as its path entry reads it."""
    _gamma_bound_for_subdir(app)
    app.press("F5")
    dialog = app.wait_for_dialog("Copy files")
    app.type_into(_destination_field(app, dialog), "new/deeper/")
    _verdict_says(app, dialog, f'The folder "{app.path("subdir", "new", "deeper")}" will be made')
    app.click("Copy", root=dialog)
    _wait_until(lambda: app.exists("subdir", "new", "deeper", "gamma.log"), "nothing arrived")


@NEEDS_KEYBOARD
def test_a_new_name_in_a_folder_still_to_be_made(app):
    _gamma_bound_for_subdir(app)
    app.press("F6")
    dialog = app.wait_for_dialog("Move files")
    app.type_into(_destination_field(app, dialog), "logs/today.log")
    _verdict_says(
        app, dialog, f'Under the name "today.log", in the folder "{app.path("subdir", "logs")}" made for it'
    )
    app.click("Move", root=dialog)
    _wait_until(lambda: app.exists("subdir", "logs", "today.log"), "nothing arrived")
    assert not app.exists("gamma.log")


@NEEDS_KEYBOARD
def test_several_cannot_go_onto_a_file(app):
    app.press("Tab")
    app.enter("subdir")
    app.press("Tab")
    app.focus_row("alpha.txt")
    app.mark_current_row()
    app.mark_current_row()
    app.press("F5")
    dialog = app.wait_for_dialog("Copy files")
    app.type_into(_destination_field(app, dialog), app.path("gamma.log"))
    _verdict_says(app, dialog, '"gamma.log" is a file, not a folder')
    assert not _sensitive(app.find("push button", "Copy", root=dialog))


@NEEDS_KEYBOARD
def test_one_file_onto_another_is_asked_about_as_a_name_taken(app):
    with open(app.path("subdir", "other.txt"), "w") as handle:
        handle.write("already there")
    _gamma_bound_for_subdir(app)
    app.press("F5")
    dialog = app.wait_for_dialog("Copy files")
    app.type_into(_destination_field(app, dialog), "other.txt")
    _verdict_says(app, dialog, 'Under the name "other.txt"')
    app.click("Copy", root=dialog)
    app.wait_for_dialog(FILE_THERE)
    app.close_dialog_gracefully(FILE_THERE)
    app.wait_for_dialog_closed(FILE_THERE)
    time.sleep(1)
    assert open(app.path("subdir", "other.txt")).read() == "already there"


@NEEDS_KEYBOARD
def test_the_options_are_folded_away(app):
    _gamma_bound_for_subdir(app)
    app.press("F5")
    dialog = app.wait_for_dialog("Copy files")
    assert _options(app, dialog) == [], "the options are out"
    _unfold_options(app, dialog, "Copy options")
    app.click("Cancel", root=dialog)


@NEEDS_KEYBOARD
def test_copy_empty_file_completes(app):
    """An empty file: a size of zero is not "the size is not counted yet".

    The dialog used to stay in "Preparing..." forever, because completion was decided
    by `copied > 0` and there was nothing to copy; the button stayed "Cancel". Now a
    completed copy closes the window, so one that never closes is that bug.
    """
    os.truncate(app.path("gamma.log"), 0)

    dialog = _copy_gamma_into_subdir(app)
    app.click("Copy", root=dialog)

    _wait_for_copy_to_close_itself(app)

    assert os.path.getsize(app.path("subdir", "gamma.log")) == 0


@NEEDS_KEYBOARD
def test_checksum_results_dialog_is_reachable(app):
    """Everything matching is said in a toast, whose button shows the results — the MD5
    pass is the copy's last part, in the background."""
    dialog = _copy_gamma_into_subdir(app)
    _unfold_options(app, dialog, "Copy options")
    _flip_option(app, dialog, CHECKSUMS)
    app.click("Copy", root=dialog)

    app.find("label", "Checksums match: 1 file", timeout=30)
    app.click("Show", depth=POPOVER_DEPTH)
    results = app.wait_for_dialog("Checksum verification result")
    app.click("Close", root=results)
    app.wait_for_dialog_closed("Checksum verification result")


def _labels_built(app, dialog):
    return len(app.find_all("label", root=dialog, depth=DIALOG_DEPTH))


@NEEDS_KEYBOARD
def test_the_lists_of_many_files_build_what_is_seen_and_are_one_stop_of_tab():
    """F5's list of files, and the MD5 results after the copy: a widget for every file
    was twenty thousand of them built before the dialog came up. The list is one stop of
    Tab, with the arrows inside it: the rows were a stop each, and the buttons sixty
    presses away."""
    files = [f"file{number:02}.txt" for number in range(60)]
    with App(files=files, dirs=["zub"]) as app:
        app.press("Tab")
        app.enter("zub")
        app.press("Tab")
        app.press("Down")
        app.press("Down")
        app.press_holding(["shift"], "End")

        app.press("F5")
        dialog = app.wait_for_dialog("Copy files")
        assert app.find("label", "file00.txt", root=dialog, depth=DIALOG_DEPTH)
        assert _labels_built(app, dialog) < 40, "a row was built for every file"
        # The field, the list, the options, and the button.
        app.tab_to(app.find("push button", "Cancel", root=dialog), limit=5)

        _unfold_options(app, dialog, "Copy options")
        _flip_option(app, dialog, CHECKSUMS)
        app.click("Copy", root=dialog)
        # The toast's button at once, not its text first: a slow machine looks for each for a
        # second or more, and the toast is gone in five.
        app.click("Show", depth=POPOVER_DEPTH, timeout=30)
        results = app.wait_for_dialog("Checksum verification result")
        assert app.find("label", "file00.txt", root=results, depth=DIALOG_DEPTH)
        assert _labels_built(app, results) < 100, "a row was built for every file"
        app.press("Escape")
        app.wait_for_dialog_closed("Checksum verification result")


def _md5_held_to(test):
    """Holds the copy and the MD5 pass after it to 50 MB a second: 200 MB copied in four
    seconds, read back twice in eight."""
    test.copy_limit = 50
    return test


@NEEDS_KEYBOARD
@_md5_held_to
def test_the_md5_pass_counts_pauses_and_stops_inside_a_file(app):
    """The MD5 pass after a copy goes by what it reads of both copies — "Verifying
    checksums: … of …" — is held by "Pause" inside a file, and stopped by
    "Cancel" at once; the file it was in is said as stopped, in the results' window.

    It looked at the pause and the cancellation between files only, handed GIO no
    cancellable, and its bar stood at the end: a 60 GB image held "Cancelling..." for tens of
    minutes, and on a server that stopped answering for ever.
    """
    with open(app.path("gamma.log"), "wb") as handle:
        handle.truncate(200_000_000)
    dialog = _copy_gamma_into_subdir(app)
    _unfold_options(app, dialog, "Copy options")
    _flip_option(app, dialog, CHECKSUMS)
    app.click("Copy", root=dialog)

    app.open_operations()
    _wait_until(
        lambda: any(text.startswith("Verifying checksums: ") and " of " in text
                    for text in _labels_in_the_list(app)),
        "the list does not count what the MD5 pass has read",
        timeout=30,
    )
    app.click_operation("Pause", GAMMA_COPY)
    # Longer than what was left of the pass: held, it is still there.
    time.sleep(9)
    assert "Cancel the operation: " + GAMMA_COPY in app.open_operations(), "the pass went on through the pause"

    stopped_at = time.monotonic()
    app.click_operation("Cancel the operation", GAMMA_COPY)
    app.wait_for_operations_done()
    assert time.monotonic() - stopped_at < 4, "the cancellation waited for the file's end"
    results = app.wait_for_dialog("Checksum verification was interrupted")
    assert app.find("label", "The verification was stopped", root=results, depth=DIALOG_DEPTH)


def test_broken_symlink_is_listed(app_with_link):
    """A broken link is visible in the panel: metadata() does not resolve through it,
    and the entry used to be dropped from the listing in silence."""
    assert "broken.link" in app_with_link.panel_files(0)


@NEEDS_KEYBOARD
def test_enter_on_a_broken_link_says_where_it_leads(app_with_link):
    app = app_with_link
    said = 'The link "broken.link" leads nowhere: "/nonexistent_target_12345" is not found'
    app.focus_row("broken.link")
    app.press("Return")
    assert app.find("label", said)
    # F3 and F4 alike, once that toast has gone.
    _wait_until(lambda: not any(label.get_name() == said for label in app.find_all("label")), "the toast stays")
    app.press("F4")
    assert app.find("label", said)


@NEEDS_KEYBOARD
def test_broken_symlink_can_be_deleted(app_with_link):
    """Since the link is visible, it must be possible to select and delete it."""
    app = app_with_link
    app.focus_row("broken.link")

    app.press("F8")
    app.click("Delete", root=app.app_root())

    _wait_until(lambda: not app.lexists("broken.link"), "the broken link is still on disk")


def _view_the_only_file(app):
    """Selects the single regular file in the panel and asks for it to be viewed."""
    app.focus_row("beta.txt")
    app.click("F3 View")


def _built_in_viewer_opened(app, timeout=5.0):
    """Whether the built-in viewer's window came up. Its title carries the path."""
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if any(title.startswith("View") for title in app.window_titles()):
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
def test_the_built_in_viewer_shows_what_the_file_holds():
    """The viewer comes up at once and reads the file off the main thread — on a server the
    window stood still until the last block — and then shows what it holds."""
    import gi

    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi

    with App(files={"beta.txt": "what the file holds\n"}) as app:
        _view_the_only_file(app)
        viewer = app.wait_for_dialog(f"View - {app.path('beta.txt')}")
        text = app.find("text", root=viewer)
        _wait_until(
            lambda: Atspi.Text.get_text(text, 0, -1) == "what the file holds\n",
            f"the viewer shows {Atspi.Text.get_text(text, 0, -1)!r}",
        )


def _viewed(app, name, content):
    """Views `name`, written with `content`, and hands back its window and its text once
    the reading is in."""
    with open(app.path(name), "wb") as fh:
        fh.write(content)
    return _view(app, name)


def _view(app, name):
    """Views `name`, already there, and hands back its window and its text once the
    reading is in."""
    import gi

    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi

    app.wait_for_file_in_panel(name)
    app.focus_row(name)
    app.click("F3 View")
    viewer = app.wait_for_dialog(f"View - {app.path(name)}")
    text = app.find("text", root=viewer)
    _wait_until(
        lambda: Atspi.Text.get_text(text, 0, 40) != "Reading…", "the reading never came in"
    )
    return viewer, Atspi.Text.get_text(text, 0, -1)


@NEEDS_KEYBOARD
def test_the_built_in_viewer_reads_text_not_in_utf8_in_the_languages_encoding():
    """An old file from Windows is in the encoding its language had there — Windows-1252 for
    English, 1251 for Russian; read as UTF-8 it came out as replacement characters. The
    encoding it was read in is said under the title. Which language has which is the unit
    tests' (src/decoding.rs)."""
    with App() as app:
        viewer, text = _viewed(app, "old.txt", "café, naïve\n".encode("cp1252"))
        assert text == "café, naïve\n"
        assert app.find("label", "Encoding: Windows-1252", root=viewer, depth=DIALOG_DEPTH)


@NEEDS_KEYBOARD
def test_the_built_in_viewer_reads_utf8_with_a_stray_byte_as_utf8():
    """A Russian text in UTF-8 with one byte of Windows-1251 in it — a "©" in a header —
    was read whole as Windows-1251. It is UTF-8, the byte a replacement character, and the
    line under the title says so."""
    with App() as app:
        viewer, text = _viewed(app, "log.txt", "Привет, мир\n".encode() + b"\xa9 example-server\n")
        assert text == "Привет, мир\n\ufffd example-server\n"
        mended = "Encoding: UTF-8, invalid bytes replaced with \ufffd"
        assert app.find("label", mended, root=viewer, depth=DIALOG_DEPTH)


@NEEDS_KEYBOARD
def test_the_built_in_viewer_shows_the_beginning_of_a_large_file_and_says_so():
    """Over a megabyte it used to show nothing but "too large"; now the first megabyte, in
    whole lines, with a banner that says how much of how much."""
    with App() as app:
        line = b"0123456789 abcdefghij\n"
        viewer, text = _viewed(app, "big.log", line * (2 * 1024 * 1024 // len(line) + 1))
        assert text.startswith("0123456789 abcdefghij\n") and text.endswith("\n")
        assert 1_000_000 < len(text) <= 1024 * 1024
        banner = "The file is large, only its beginning is shown: 1.0\xa0MB of 2.1\xa0MB"
        assert app.find("label", banner, root=viewer, depth=DIALOG_DEPTH)


@NEEDS_KEYBOARD
def test_the_built_in_viewer_tells_what_is_not_text_by_its_bytes_and_names_its_type():
    """A file with no extension at all, and a PNG inside: the list of extensions let it
    through as text, a NUL past the first kilobyte would have too. It is named with its
    type, GIO's."""
    with App() as app:
        png = b"\x89PNG\r\n\x1a\n" + b"\x00\x00\x00\rIHDR" + bytes(range(256)) * 8
        _, text = _viewed(app, "picture", png)
        assert text.startswith('"picture" is not text: '), text
        assert "PNG" in text, text
        assert "F4" in text


@NEEDS_KEYBOARD
def test_the_built_in_viewer_says_a_pipe_has_nothing_to_show():
    """A FIFO is not opened — it would wait for a writer — and the viewer says why there is
    nothing, in a sentence of its own: it used to be "not a regular file", in English."""
    with App() as app:
        os.mkfifo(app.path("pipe"))
        _, text = _view(app, "pipe")
        assert text == '"pipe" is an online document or a special file: there are no contents in it to show.'


@NEEDS_KEYBOARD
@NEEDS_PREVIEWER
def test_external_previewer_replaces_the_built_in_viewer():
    """With the previewer on, F3 hands the file over instead of opening the viewer.

    What Sushi then renders is Sushi's business and is not asserted on — its window is
    a nameless panel to AT-SPI, the same way GtkShortcutsWindow is.

    Its window is closed afterwards, through Sushi's own Close: it is another process's
    and outlives the application. Left open on the Wayland run's shell it took the focus
    back whenever a test's window closed, and once it held it, the shell gave no later
    window the keyboard — every test after it that typed failed.
    """
    try:
        with App(files=["beta.txt"], settings={"use-external-previewer": "true"}) as app:
            _view_the_only_file(app)
            assert not _built_in_viewer_opened(app), (
                "the external previewer is enabled, yet the built-in viewer opened: "
                f"{app.window_titles()}"
            )
    finally:
        subprocess.run(
            ["gdbus", "call", "--session",
             "--dest", "org.gnome.NautilusPreviewer",
             "--object-path", "/org/gnome/NautilusPreviewer",
             "--method", "org.gnome.NautilusPreviewer2.Close"],
            capture_output=True, timeout=30, check=False,
        )


def test_view_button_disabled_on_the_parent_row(app):
    """The view and edit buttons are greyed while the cursor is on "..", where it starts."""
    import gi

    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi

    for label in ("F3 View", "F4 Edit"):
        button = app.find("push button", label)
        states = button.get_state_set()
        assert not states.contains(Atspi.StateType.SENSITIVE), f"{label} is enabled on \"..\""


@pytest.mark.parametrize("language", _languages())
def test_the_interface_comes_translated(language, a_real_locale):
    """Every language in po/LINGUAS reaches the screen: a button's label from the markup, which
    GtkBuilder translates, and a column's title made in Rust, through `tr!`.

    The rest of the tests run untranslated and look for the msgids, so a catalogue that is
    never bound would go unnoticed. What to expect is read from the catalogue itself: a
    translator's change breaks nothing here, and a new language is a line in LINGUAS."""
    catalogue = _catalogue(language)
    button, column = catalogue.gettext("F5 Copy"), catalogue.pgettext("file list column", "Modified")
    if button == "F5 Copy" or column == "Modified":
        pytest.skip(f"po/{language}.po says these two as the sources do, so there is nothing to see")
    with App(files=["alpha.txt"], real_locale=a_real_locale, language=language) as app:
        assert app.find("push button", button) is not None
        assert column in app.panel_columns()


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
    ours = complaints(output)
    assert not ours, "GTK complained while shutting down:\n" + "\n".join(ours)


# --- the window's size and the divider between the panels ------------------------------

# A size both runs can give: wider than the toolbar lets the window be, narrower than the
# X11 run's screen (1280), which openbox does not let it pass. How wide the toolbar is
# goes by the font: about 1142 pixels in Ubuntu's, 1203 to 1209 in DejaVu Sans or
# Nimbus Sans, which a CI machine has instead — and a resize below that stopped there.
WINDOW_SIZED = {"window-width": "1250", "window-height": "700"}
WINDOW_RESIZED = (1270, 760)
WINDOW_KEYS = ("window-width", "window-height", "window-maximized")


def _left_share(app):
    """How much of the two file lists' width the left one takes."""
    left, right = app.panel_widths()
    return left / (left + right)


def _sizes(app):
    """The main window's size on the display and in the application."""
    return app.window_size(), app.app_window_size()


def _wait_for_window(app, fits, what):
    """Waits until both the display and the application have the window `fits` takes:
    the display can be first, and a close then keeps the size the application still had —
    one full run in five or so on X11."""
    _wait_until(lambda: all(fits(size) for size in _sizes(app)), f"{what}: {_sizes(app)}")


def _resize_window(app, size):
    """Resizes the window as a hand would, and again until both the display and the
    application have the size. On a CI machine's Wayland run the one resize asked for as
    the window had just come up was not taken at all: both still had the size it opened
    at, ten seconds on. The cause is not known; a hand would drag again, once a second."""
    asked = [time.monotonic()]

    def taken():
        if all(had == size for had in _sizes(app)):
            return True
        if time.monotonic() - asked[0] > 1:
            app.resize_window(*size)
            asked[0] = time.monotonic()
        return False

    app.resize_window(*size)
    _wait_until(taken, f"the window is not {size[0]}×{size[1]}: {_sizes(app)}")


def test_the_window_opens_at_the_size_it_was_closed_at():
    """Seeded as a close leaves it, the size is the window's from the start; resized as a
    hand would, the new one is what the close writes — and GTK says nothing about it."""
    with App(files=["alpha.txt"], settings=WINDOW_SIZED) as app:
        _wait_for_window(app, lambda size: size == (1250, 700), "the window is not 1250×700")
        _resize_window(app, WINDOW_RESIZED)
        code, output = app.close_window_gracefully()
        assert code == 0 and not complaints(output), output
        assert [app.get_setting(key) for key in WINDOW_KEYS] == ["1270", "760", "false"]


def test_a_maximized_window_comes_back_maximized_and_keeps_its_own_size():
    """What is kept of a maximized window is the size it comes back to when restored."""
    with App(files=["alpha.txt"], settings=WINDOW_SIZED) as app:
        _wait_for_window(app, lambda size: size == (1250, 700), "the window is not 1250×700")
        app.click("Maximize")
        _wait_for_window(app, lambda size: size[1] > 700, "the window was never maximized")
        app.close_window_gracefully()
        assert [app.get_setting(key) for key in WINDOW_KEYS] == ["1250", "700", "true"]

    with App(files=["alpha.txt"], settings={**WINDOW_SIZED, "window-maximized": "true"}) as app:
        _wait_until(lambda: app.window_size()[1] > 700, f"it opened at {app.window_size()}, not maximized")


@NEEDS_KEYBOARD
def test_the_divider_comes_back_where_it_was_unless_the_preferences_say_not_to():
    """Kept as a share of the width; turned off in the preferences, the panels go even at
    once, and start even.

    The share is one a panel can have with any font: 0.3 of the window was narrower than
    a panel goes with DejaVu Sans, which a CI machine has, and the divider stopped at 0.33.
    """
    with App(files=["alpha.txt"], settings={**WINDOW_SIZED, "panel-split": "0.4"}) as app:
        _wait_until(lambda: _left_share(app) < 0.45, f"the lists are {app.panel_widths()}")
        app.close_window_gracefully()
        assert abs(float(app.get_setting("panel-split")) - 0.4) < 0.01

    with App(files=["alpha.txt"], settings={**WINDOW_SIZED, "panel-split": "0.4"}) as app:
        _wait_until(lambda: _left_share(app) < 0.45, f"the lists are {app.panel_widths()}")
        app.activate_action("preferences")
        window = app.wait_for_dialog("Preferences")
        app.find("check box", "Remember where the panels are divided", root=window, depth=40).do_action(0)
        _wait_until(lambda: app.get_setting("remember-panel-split") == "false", "the switch was not kept")
        _wait_until(lambda: abs(_left_share(app) - 0.5) < 0.01, f"the lists are {app.panel_widths()}")

    with App(files=["alpha.txt"], settings={**WINDOW_SIZED, "panel-split": "0.4", "remember-panel-split": "false"}) as app:
        _wait_until(lambda: abs(_left_share(app) - 0.5) < 0.01, f"the lists are {app.panel_widths()}")


@NEEDS_KEYBOARD
def test_closing_the_window_with_the_completion_up_is_clean():
    """The completion's list is a popover parented to the path entry by hand, and taken
    off it by hand in the panel's dispose. Closing the window while it is up is the case
    that would show it if that were missed."""
    app = App(files=["alpha.txt"], dirs=["subdir"])
    try:
        app.press("l", mods=["ctrl"])
        app.type_into(app.path_entry(0), "su")
        _wait_for_completion_row(app, "subdir")
        code, output = app.close_window_gracefully()
    finally:
        app.close()

    assert code == 0, f"the application exited with {code}:\n{output}"
    ours = complaints(output)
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
    app.enter("dest")
    app.press("Tab")
    app.focus_row(name)
    app.press("F5")
    return app.wait_for_dialog("Copy files")


@NEEDS_KEYBOARD
def test_copying_an_empty_folder_creates_it(app_with_tree):
    """F5 on an empty folder must produce that folder at the destination.

    It used to report "done" and create nothing whatsoever: an empty directory adds
    no files to a file-only list, so there was nothing for the copy to do.
    """
    app = app_with_tree

    dialog = _copy_into_dest(app, "empty")
    app.click("Copy", root=dialog)
    _wait_until(
        lambda: os.path.isdir(app.path("dest", "empty")),
        f"dest holds {os.listdir(app.path('dest'))}",
    )


@NEEDS_KEYBOARD
def test_copying_a_folder_keeps_links_and_empty_subfolders(app_with_tree):
    """Everything in the tree must arrive, not just its regular files."""
    app = app_with_tree

    dialog = _copy_into_dest(app, "tree")
    app.click("Copy", root=dialog)
    _wait_until(lambda: app.exists("dest", "tree", "inner.txt"), "the ordinary file did not arrive")
    app.wait_for_operations_done()
    assert os.path.isdir(app.path("dest", "tree", "hollow")), \
        "the empty subfolder was lost"
    assert os.path.islink(app.path("dest", "tree", "link.txt")), \
        "the symbolic link was lost or turned into a copy of its target"


@NEEDS_KEYBOARD
def test_folder_conflict_offers_merging(app_with_tree):
    """A folder over a folder is a choice, not a foregone conclusion.

    "Replace" used to mean merging silently, so there was no way to ask for the
    destination folder to actually be replaced — or to know that it would not be.
    """
    app = app_with_tree
    os.mkdir(app.path("dest", "tree"))

    dialog = _copy_into_dest(app, "tree")
    app.click("Copy", root=dialog)

    conflict = app.wait_for_dialog(FOLDER_THERE)
    assert app.find("push button", "Merge", root=conflict) is not None
    assert app.find("push button", "Replace", root=conflict) is not None


@NEEDS_KEYBOARD
def test_an_old_folder_that_cannot_be_deleted_is_said_to_be_left_beside_the_new(app_with_tree):
    """"Replace" on a folder moves the old one aside, and deletes it once the copy is done.
    A deletion that failed went to the log alone: the old folder stayed under a name of
    ours, and nothing said so."""
    app = app_with_tree
    locked = app.path("dest", "tree", "locked")
    os.makedirs(locked)
    with open(os.path.join(locked, "x.txt"), "w") as handle:
        handle.write("x")
    os.chmod(locked, 0o555)
    try:
        dialog = _copy_into_dest(app, "tree")
        app.click("Copy", root=dialog)
        conflict = app.wait_for_dialog(FOLDER_THERE)
        app.click("Replace", root=conflict)
        said = (
            f'The old folder "{app.path("dest", "tree")}" could not be deleted: '
            "it is beside the new one, under the name"
        )
        _wait_until(
            lambda: any(
                (label.get_name() or "").startswith(said)
                for label in app.find_all("label", depth=POPOVER_DEPTH)
            ),
            "no toast said the old folder was left beside the new one",
        )
        assert app.exists("dest", "tree", "inner.txt")
        assert not app.exists("dest", "tree", "locked")
    finally:
        for root, folders, _ in os.walk(app.path("dest")):
            for folder in folders:
                os.chmod(os.path.join(root, folder), 0o755)


@NEEDS_KEYBOARD
def test_moving_a_folder_with_replace_really_replaces_it(app_with_tree):
    """F6 + "Replace" on a folder has to take the old one away.

    Within one volume the move went through a bare `fs::rename`, which refuses a
    destination directory that is not empty — so the answer the user gave was reported
    back as "Nothing was moved" with no reason. The old folder is now moved aside
    first and thrown away once the source has arrived, which is what F5 has always done.

    "Merge" is offered here too now, and the two must not be the same thing: this asserts
    that what was in the destination is gone, not merged into.
    """
    app = app_with_tree
    os.mkdir(app.path("dest", "tree"))
    with open(app.path("dest", "tree", "stale.txt"), "w") as handle:
        handle.write("stale")

    app.press("Tab")
    app.enter("dest")
    app.press("Tab")
    app.focus_row("tree")
    app.press("F6")
    _confirm_move(app)

    conflict = app.wait_for_dialog(FOLDER_THERE)
    # Merging is offered for a move now, and it is a different answer from replacing.
    assert app.find("push button", "Merge", root=conflict) is not None
    app.click("Replace", root=conflict)
    app.wait_for_dialog_closed(FOLDER_THERE)
    _wait_until(lambda: not app.exists("tree"), "the source folder is still where it was")
    app.wait_for_operations_done()
    assert app.exists("dest", "tree", "inner.txt"), "the moved folder did not arrive"
    assert not app.exists("dest", "tree", "stale.txt"), "the replaced folder was merged into, not replaced"


@NEEDS_KEYBOARD
def test_copying_a_file_onto_a_folder_of_its_name_is_refused(app_with_tree):
    """F5 of a file onto a folder of its name is refused before any question, as F6 is.

    The conflict dialog used to call that folder a file, and "Replace" took the whole
    folder away: moved aside, then deleted once the one file had arrived.
    """
    app = app_with_tree
    os.makedirs(app.path("dest", "alpha.txt"))
    with open(app.path("dest", "alpha.txt", "precious.txt"), "w") as handle:
        handle.write("keep")

    dialog = _copy_into_dest(app, "alpha.txt")
    app.click("Copy", root=dialog)

    reason = (
        '"alpha.txt" in the target folder is a folder, and a file cannot take its place. Remove the folder '
        'first, or copy the file under another name.'
    )
    assert app.find("label", reason, root=app.app_root()) is not None
    assert not {FILE_THERE, FOLDER_THERE} & set(app.window_titles())
    with open(app.path("dest", "alpha.txt", "precious.txt")) as handle:
        assert handle.read() == "keep"


@NEEDS_KEYBOARD
def test_replace_all_on_a_folder_leaves_files_to_their_own_question():
    """"Replace all folders" answers for the folders further down the list, and for them only.

    Pressed on a file, "Replace all" used to sweep up the folders after it as well, and a
    whole folder went for good with no question about it.
    """
    with App(
        files={
            "z.txt": "new",
            "d1/new1.txt": "new",
            "d2/new2.txt": "new",
            "dest/z.txt": "old",
            "dest/d1/stale1.txt": "old",
            "dest/d2/stale2.txt": "old",
        },
    ) as app:
        app.press("Tab")
        app.enter("dest")
        app.press("Tab")
        app.focus_row("d1")
        app.mark_current_row()
        app.mark_current_row()
        app.focus_row("z.txt")
        app.mark_current_row()
        app.press("F5")
        dialog = app.wait_for_dialog("Copy files")
        app.click("Copy", root=dialog)

        conflict = app.wait_for_dialog(FOLDER_THERE)
        app.click("Replace all folders", root=conflict)

        # d2 is taken without a word; the file still gets its question.
        about_the_file = 'A file named "z.txt" already exists in the target folder.'
        app.find("label", about_the_file, root=app.app_root())
        conflict = app.wait_for_dialog(FILE_THERE)
        app.click("Skip", root=conflict)
        app.wait_for_dialog_closed(FILE_THERE)
        app.wait_for_operations_done()

        assert app.exists("dest", "d1", "new1.txt") and not app.exists("dest", "d1", "stale1.txt")
        assert app.exists("dest", "d2", "new2.txt") and not app.exists("dest", "d2", "stale2.txt")
        with open(app.path("dest", "z.txt")) as handle:
            assert handle.read() == "old", "the file was replaced without its own answer"


def _merge_tree_into_dest(app, operation):
    """F5 or F6 of "tree" into dest, where a "tree" is already: "Merge" answered."""
    if operation == "copy":
        dialog = _copy_into_dest(app, "tree")
        app.click("Copy", root=dialog)
        conflict = app.wait_for_dialog(FOLDER_THERE)
    else:
        app.press("Tab")
        app.enter("dest")
        app.press("Tab")
        app.focus_row("tree")
        app.press("F6")
        _confirm_move(app)
        conflict = app.wait_for_dialog(FOLDER_THERE)
    app.click("Merge", root=conflict)


MERGE_QUESTION = 'Some of these files are in "tree" already'


@NEEDS_KEYBOARD
def test_merging_asks_once_about_the_files_already_there(app_with_tree):
    """"Merge" used to overwrite every file of the same name inside, in silence. The files
    already there are now listed in one question before the copy, and kept if so answered;
    the rest of the folder is copied as ever."""
    app = app_with_tree
    os.makedirs(app.path("dest", "tree"))
    with open(app.path("dest", "tree", "inner.txt"), "w") as handle:
        handle.write("there")

    _merge_tree_into_dest(app, "copy")
    question = app.wait_for_dialog(MERGE_QUESTION)
    assert app.find("label", "inner.txt", root=question, depth=DIALOG_DEPTH) is not None
    app.click("Keep", root=question)
    app.wait_for_dialog_closed(MERGE_QUESTION)
    app.wait_for_operations_done()

    with open(app.path("dest", "tree", "inner.txt")) as handle:
        assert handle.read() == "there", "the file already there was replaced"
    assert os.path.isdir(app.path("dest", "tree", "hollow")), "the rest of the folder was not copied"
    assert os.path.islink(app.path("dest", "tree", "link.txt"))
    kept = "1 file was not replaced: it was in the target folder already"
    assert app.find("label", kept, timeout=20, depth=POPOVER_DEPTH)


@NEEDS_KEYBOARD
def test_merging_can_replace_every_file_already_there(app_with_tree):
    app = app_with_tree
    os.makedirs(app.path("dest", "tree"))
    with open(app.path("dest", "tree", "inner.txt"), "w") as handle:
        handle.write("there")

    _merge_tree_into_dest(app, "copy")
    question = app.wait_for_dialog(MERGE_QUESTION)
    app.click("Replace all", root=question)
    app.wait_for_dialog_closed(MERGE_QUESTION)
    app.wait_for_operations_done()

    with open(app.path("dest", "tree", "inner.txt")) as handle:
        assert handle.read() == "inner"


@NEEDS_KEYBOARD
def test_merging_replaces_only_the_older_files_when_asked_to():
    now = time.time()
    with App(
        files={
            "tree/older-there.txt": "copied",
            "tree/newer-there.txt": "copied",
            "dest/tree/older-there.txt": "there",
            "dest/tree/newer-there.txt": "there",
        },
        mtimes={
            "tree/older-there.txt": now - 60,
            "dest/tree/older-there.txt": now - 86400,
            "tree/newer-there.txt": now - 86400,
            "dest/tree/newer-there.txt": now - 60,
        },
    ) as app:
        _merge_tree_into_dest(app, "copy")
        question = app.wait_for_dialog(MERGE_QUESTION)
        assert app.find("label", "newer in the source", root=question, depth=DIALOG_DEPTH) is not None
        assert app.find("label", "older in the source", root=question, depth=DIALOG_DEPTH) is not None
        app.click("Replace older", root=question)
        app.wait_for_dialog_closed(MERGE_QUESTION)
        app.wait_for_operations_done()

        with open(app.path("dest", "tree", "older-there.txt")) as handle:
            assert handle.read() == "copied", "the older file there was not replaced"
        with open(app.path("dest", "tree", "newer-there.txt")) as handle:
            assert handle.read() == "there", "the newer file there was replaced"


@NEEDS_KEYBOARD
def test_a_copy_keeps_its_date_and_merged_again_is_no_newer():
    """A copy had the day it was made. The question before a merge then called the copy of
    an old file newer than work done since, and "Replace older" replaced the work
    with the old contents. The same folder copied twice: its file has the same date there."""
    long_ago = 1_500_000_000
    with App(files={"tree/inner.txt": "inner"}, dirs=["dest"], mtimes={"tree/inner.txt": long_ago}) as app:
        dialog = _copy_into_dest(app, "tree")
        app.click("Copy", root=dialog)
        _wait_until(lambda: app.exists("dest", "tree", "inner.txt"), "tree was never copied into dest")
        app.wait_for_operations_done()
        assert os.path.getmtime(app.path("dest", "tree", "inner.txt")) == long_ago

        app.focus_row("tree")
        app.press("F5")
        dialog = app.wait_for_dialog("Copy files")
        app.click("Copy", root=dialog)
        app.click("Merge", root=app.wait_for_dialog(FOLDER_THERE))
        question = app.wait_for_dialog(MERGE_QUESTION)
        assert app.find("label", "the same date", root=question, depth=DIALOG_DEPTH) is not None
        app.click("Cancel", root=question)
        app.wait_for_dialog_closed(MERGE_QUESTION)


def _umask():
    """The umask the application inherits from the tests, as the kernel gives it."""
    with open("/proc/self/status") as status:
        return next(int(line.split()[1], 8) for line in status if line.startswith("Umask:"))


@NEEDS_KEYBOARD
def test_a_copy_runs_as_no_one_else_and_leaves_the_folder_it_merges_into_private(app_with_tree):
    """A copy is given what cp gives one: no set-user-id — a program of the user's copied
    into an administrator's place ran as root — and the umask taken off. A folder merged
    into keeps its own permissions: it took the source folder's, and a private one was
    opened to everyone."""
    app = app_with_tree
    os.makedirs(app.path("dest", "tree"))
    os.chmod(app.path("dest", "tree"), 0o700)
    with open(app.path("tree", "run"), "w") as handle:
        handle.write("#!/bin/sh\n")
    os.chmod(app.path("tree", "run"), 0o4755)

    _merge_tree_into_dest(app, "copy")
    app.wait_for_operations_done()
    _wait_until(lambda: app.exists("dest", "tree", "run"), "tree was never merged into dest")

    assert _mode(app, "dest", "tree") == 0o700, oct(_mode(app, "dest", "tree"))
    assert _mode(app, "dest", "tree", "run") == 0o755 & ~_umask(), oct(_mode(app, "dest", "tree", "run"))


@NEEDS_KEYBOARD
def test_a_merging_move_leaves_in_the_source_what_it_kept(app_with_tree):
    """F6 used to delete the whole source tree after the copy — what the merge had kept
    included, and it existed nowhere else. Only what was copied goes now."""
    app = app_with_tree
    os.makedirs(app.path("dest", "tree"))
    with open(app.path("dest", "tree", "inner.txt"), "w") as handle:
        handle.write("there")

    _merge_tree_into_dest(app, "move")
    question = app.wait_for_dialog(MERGE_QUESTION)
    app.click("Keep", root=question)
    app.wait_for_dialog_closed(MERGE_QUESTION)
    app.wait_for_operations_done()

    with open(app.path("dest", "tree", "inner.txt")) as handle:
        assert handle.read() == "there"
    with open(app.path("tree", "inner.txt")) as handle:
        assert handle.read() == "inner", "the file the merge kept was deleted from the source"
    assert not app.lexists("tree", "link.txt"), "the link was not moved"
    assert os.path.islink(app.path("dest", "tree", "link.txt"))
    assert not app.exists("tree", "hollow"), "the empty folder was not moved"
    assert app.find("label", '1 file stayed in "tree"', timeout=20, depth=POPOVER_DEPTH)


@NEEDS_KEYBOARD
def test_ctrl_z_does_not_take_back_a_folder_a_move_merged_into(app_with_tree):
    """Undoing a move that merged "tree" into a folder that was there took that folder back
    whole, with what it held before. It is not undone now, and says why; and the message that it
    is done has no button for it."""
    app = app_with_tree
    os.makedirs(app.path("dest", "tree"))
    with open(app.path("dest", "tree", "old.txt"), "w") as handle:
        handle.write("there before")

    _merge_tree_into_dest(app, "move")
    app.wait_for_operations_done()
    _wait_until(lambda: app.exists("dest", "tree", "inner.txt"), "tree was never merged into dest")
    assert app.find("label", "1 item moved", depth=POPOVER_DEPTH)
    buttons = [button.get_name() for button in app.find_all("push button", depth=POPOVER_DEPTH)]
    assert "Undo" not in buttons, "undoing is offered"

    _undo(app)
    assert app.find(
        "label", "It cannot be undone: the move merged into what was there", timeout=20, depth=POPOVER_DEPTH
    )
    time.sleep(1)
    assert app.exists("dest", "tree", "old.txt"), "what was there before went with the undo"
    assert app.exists("dest", "tree", "inner.txt")
    assert not app.exists("tree")


@NEEDS_KEYBOARD
def test_ctrl_z_puts_back_what_a_move_did_not_merge(app_with_tree):
    """Of a move that merged one item and not another, undoing puts back the other and says
    the merged one stays."""
    app = app_with_tree
    os.makedirs(app.path("dest", "tree"))
    with open(app.path("dest", "tree", "old.txt"), "w") as handle:
        handle.write("there before")

    app.press("Tab")
    app.focus_row("dest")
    app.press("Return")
    _wait_for_path(app, app.path("dest"), side=1)
    app.press("Tab")
    app.focus_row("tree")
    app.mark_current_row()
    app.focus_row("alpha.txt")
    app.mark_current_row()
    app.press("F6")
    _confirm_move(app)
    conflict = app.wait_for_dialog(FOLDER_THERE)
    app.click("Merge", root=conflict)
    app.wait_for_operations_done()
    _wait_until(
        lambda: app.exists("dest", "alpha.txt") and app.exists("dest", "tree", "inner.txt"),
        "nothing was moved",
    )

    _undo(app)
    _wait_until(lambda: app.exists("alpha.txt"), "alpha.txt was never put back")
    assert app.find(
        "label",
        'The folder "tree" stays where it is: the move merged it into the one that was there',
        timeout=20,
        depth=POPOVER_DEPTH,
    )
    assert not app.exists("dest", "alpha.txt")
    assert app.exists("dest", "tree", "old.txt")
    assert app.exists("dest", "tree", "inner.txt")
    assert not app.exists("tree")


@NEEDS_KEYBOARD
def test_a_folder_holding_what_is_moved_is_merged_and_not_replaced():
    """project/project taken a level up, as an archive unpacks: "Replace" would take the
    outer folder away with the inner one in it, and is not offered; "Merge" is."""
    with App(files={"project/project/inner.txt": "inner", "project/outer.txt": "outer"}) as app:
        app.enter("project")
        app.focus_row("project")
        app.press("F6")
        _confirm_move(app)
        conflict = app.wait_for_dialog(FOLDER_THERE)
        said = [label.get_name() for label in app.find_all("label", root=conflict, depth=DIALOG_DEPTH)]
        why = "The folder cannot be replaced: what is being moved is inside it."
        assert any(text.endswith(why) for text in said), said
        buttons = [b.get_name() for b in app.find_all("push button", root=conflict, depth=DIALOG_DEPTH)]
        assert "Replace" not in buttons and "Merge" in buttons, buttons
        app.click("Merge", root=conflict)
        app.wait_for_operations_done()
        _wait_until(lambda: app.exists("project", "inner.txt"), "the inner folder was never merged")
        assert app.exists("project", "outer.txt") and not app.exists("project", "project")


@NEEDS_KEYBOARD
def test_calling_the_merge_question_off_copies_nothing(app_with_tree):
    app = app_with_tree
    os.makedirs(app.path("dest", "tree"))
    with open(app.path("dest", "tree", "inner.txt"), "w") as handle:
        handle.write("there")

    _merge_tree_into_dest(app, "copy")
    question = app.wait_for_dialog(MERGE_QUESTION)
    app.click("Cancel", root=question)
    app.wait_for_dialog_closed(MERGE_QUESTION)
    time.sleep(1.5)

    assert not os.path.exists(app.path("dest", "tree", "hollow")), "something was copied"
    with open(app.path("dest", "tree", "inner.txt")) as handle:
        assert handle.read() == "there"


@NEEDS_KEYBOARD
def test_closing_the_conflict_dialog_cancels_the_copy(app_with_tree):
    """Shutting the question down with the window's own X button must mean "Cancel".

    Every answer used to arrive through one of the five buttons, so closing the window
    called nothing at all: the callback carrying the rest of the walk — the remaining
    selection, every decision taken so far, the panels — was simply dropped. Nothing was
    copied, nothing was moved, and there was no toast and no line in the log to say so.
    """
    app = app_with_tree
    os.mkdir(app.path("dest", "tree"))
    marker = app.path("dest", "tree", "untouched.txt")
    with open(marker, "w") as handle:
        handle.write("still here")

    dialog = _copy_into_dest(app, "tree")
    app.click("Copy", root=dialog)

    app.wait_for_dialog(FOLDER_THERE)
    app.close_dialog_gracefully(FOLDER_THERE)
    app.wait_for_dialog_closed(FOLDER_THERE)

    # Long enough that a copy which ignored the cancellation would have finished.
    time.sleep(2)
    assert app.proc.poll() is None, "the application died on the close request"
    assert open(marker).read() == "still here"
    assert app.window_titles() == [""], "a window was left behind"


@NEEDS_KEYBOARD
@copies_slowly
def test_cancelling_from_the_operations_list_stops_the_copy(app):
    """"Cancel" in the list stops the copy, and what it was writing goes with it; what
    was not copied stays marked, for another go.

    The cancellation once reached only one of its two ways in — a flag set by a button and
    by nothing else — and the copy carried on invisibly, the file turning up complete.
    """
    with open(app.path("gamma.log"), "wb") as handle:
        handle.truncate(BIG)
    _gamma_bound_for_subdir(app)
    app.mark_current_row()
    app.press("F5")
    dialog = app.wait_for_dialog("Copy files")
    app.click("Copy", root=dialog)
    app.click_operation("Pause", GAMMA_COPY)
    app.click_operation("Cancel the operation", GAMMA_COPY)
    app.wait_for_operations_done()

    # Long enough that a copy which ignored the cancellation would have gone on.
    time.sleep(2)
    assert app.proc.poll() is None, "the application died on the cancellation"
    # Whatever the temporary files are called — ours once, GIO's .goutputstream-* now.
    leftovers = os.listdir(app.path("subdir"))
    assert leftovers == [], f"a cancelled copy left something behind: {leftovers}"
    assert app.marked_rows(0) == ["gamma.log"]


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
    app.enter("dest")
    app.press("Tab")
    app.focus_row("alpha.txt")
    app.press("F6")
    _confirm_move(app)

    app.wait_for_dialog(FILE_THERE)


# --- archives -----------------------------------------------------------------
#
# An archive is opened by mounting it with gvfs and walking into the FUSE path that
# comes back, so the whole feature only exists when gvfsd-archive is installed.


def _archives_can_be_opened():
    """Whether a mounted archive can get a local path in this environment.

    Two things have to hold. The backend must be installed, and gvfsd-fuse must be able to
    own ``$XDG_RUNTIME_DIR/gvfs`` — only one daemon can, and the login session already
    holds the real one. So being on a session bus of our own while pointed at the login
    session's runtime directory is the combination that cannot work: the archive mounts
    and has no local path. That is an environment which cannot run these tests, not a
    defect to report.

    Note what is *not* used here: whether ``$XDG_RUNTIME_DIR/gvfs`` is a mount. Our own
    gvfsd-fuse mounts there too, as soon as anything touches gvfs — including the Sushi
    activation above — so that test says nothing about whose mount it is, and would skip
    these tests depending on how early they happened to be collected.
    """
    if not any(
        os.path.exists(p)
        for p in ("/usr/libexec/gvfsd-archive", "/usr/lib/gvfs/gvfsd-archive")
    ):
        return False

    runtime = os.environ.get("XDG_RUNTIME_DIR", "")
    on_our_own_bus = f"unix:path={runtime}/bus" not in os.environ.get(
        "DBUS_SESSION_BUS_ADDRESS", ""
    )
    return not (on_our_own_bus and runtime == f"/run/user/{os.getuid()}")


NEEDS_ARCHIVES = pytest.mark.skipif(
    not _archives_can_be_opened(),
    reason="archives cannot be mounted here: either the gvfs archive backend is missing, "
           "or the login session holds $XDG_RUNTIME_DIR/gvfs and this bus is not its own. "
           "Run under tests/gui/wayland-session.sh or x11-session.sh: they give the bus a "
           "runtime directory of its own",
)


@pytest.fixture
def app_with_archive():
    """A home directory holding one zip with a folder inside it."""
    instance = App(
        files=["alpha.txt"],
        archives={
            "backup.zip": {
                "top.txt": "hello from the archive",
                "sub/inner.txt": "nested",
            }
        },
    )
    try:
        yield instance
    finally:
        instance.close()


def _enter_the_archive(app):
    """Walks into backup.zip and returns the panel's contents."""
    app.focus_row("backup.zip")
    app.press("Return")
    # Mounting goes over D-Bus and the panel is refreshed from the callback.
    for _ in range(30):
        time.sleep(0.5)
        files = app.panel_files(0, timeout=0.5)
        if "top.txt" in files:
            return files

    raise AssertionError(
        f"never entered the archive; the panel shows {app.panel_files(0)}, "
        f"and gvfs holds {sorted(os.listdir(gvfs_dir())) if os.path.isdir(gvfs_dir()) else 'nothing'}"
    )


@NEEDS_KEYBOARD
@NEEDS_ARCHIVES
def test_entering_an_archive_shows_its_contents(app_with_archive):
    """Enter on a zip opens it in the panel, rather than handing it to an application."""
    files = _enter_the_archive(app_with_archive)

    assert "sub" in files, f"the folder inside the archive is missing: {files}"
    assert "top.txt" in files


@NEEDS_KEYBOARD
@NEEDS_ARCHIVES
def test_leaving_an_archive_returns_to_the_folder_it_lives_in(app_with_archive):
    """"..'' at the top of an archive goes back to the archive's own folder.

    Without the override it would lead to the gvfs mount directory, which lists every
    mount in the session and is not where the user came from.
    """
    app = app_with_archive
    _enter_the_archive(app)

    app.enter("..")

    files = app.panel_files(0)
    assert "backup.zip" in files, f"did not come back to the archive's folder: {files}"
    assert "alpha.txt" in files


@NEEDS_KEYBOARD
@NEEDS_ARCHIVES
def test_creating_a_folder_inside_an_archive_is_refused(app_with_archive):
    """The backend is read-only, so F7 says so instead of opening the dialog."""
    app = app_with_archive
    _enter_the_archive(app)

    app.press("F7")

    assert app.find("label", "A folder cannot be created inside an archive") is not None
    assert "Create a new folder" not in app.window_titles()


@NEEDS_KEYBOARD
@NEEDS_ARCHIVES
def test_copying_a_file_out_of_an_archive(app_with_archive):
    """Extracting is an ordinary copy, which is the whole point of the mount.

    The right panel stays in the home directory while the left one walks into the
    archive, so F5 goes from inside it to outside.
    """
    app = app_with_archive
    _enter_the_archive(app)

    app.focus_row("top.txt")
    app.press("F5")

    dialog = app.wait_for_dialog("Copy files")
    app.click("Copy", root=dialog)
    _wait_until(lambda: app.exists("top.txt"), "the file never came out of the archive")
    app.wait_for_operations_done()
    with open(app.path("top.txt")) as fh:
        assert fh.read() == "hello from the archive", "the contents did not survive"


@NEEDS_KEYBOARD
@NEEDS_ARCHIVES
def test_moving_a_file_out_of_an_archive_is_refused(app_with_archive):
    """A move would have to delete the source, and the archive will not allow that.

    Left alone it would copy the file and then fail to remove it — a half-done operation
    with a message about an unsupported operation. Refusing up front and naming the
    alternative is the better answer.
    """
    app = app_with_archive
    _enter_the_archive(app)

    app.focus_row("top.txt")
    app.press("F6")

    assert app.find("label", "A file cannot be moved out of an archive, only copied")
    assert not app.exists("top.txt"), "the file was moved out despite the refusal"


@pytest.fixture
def app_with_a_crafted_archive():
    """A zip whose members climb out of it: gvfs lists a folder named `..` in its root and
    in `dir`, which a walk went into — to the archive's root, then to gvfs's, round and
    round."""
    instance = App(
        archives={
            "crafted.zip": {
                "top.txt": "hello from the archive",
                ".hidden.txt": "hidden",
                "dir/a.txt": "a",
                "../evil.txt": "evil",
                "dir/../../evil2.txt": "evil2",
            }
        },
    )
    try:
        yield instance
    finally:
        instance.close()


@NEEDS_KEYBOARD
@NEEDS_ARCHIVES
def test_an_archives_own_dot_dot_is_not_listed(app_with_a_crafted_archive):
    """With the hidden files shown, the archive's root has one ".." — the panel's own,
    which leads back to the archive's folder — and not the archive's, which led to gvfs's
    folder of every mount."""
    app = app_with_a_crafted_archive
    app.focus_row("crafted.zip")
    app.press("Return")
    _wait_until(lambda: "top.txt" in app.panel_files(0), "never entered the archive")

    app.press("h", mods=["ctrl"])
    _wait_until(
        lambda: ".hidden.txt" in app.panel_files(0), "Ctrl+H did not reveal the hidden files"
    )
    files = app.panel_files(0)
    assert files.count("..") == 1, f"the archive's own '..' is listed: {files}"


@NEEDS_KEYBOARD
@NEEDS_ARCHIVES
def test_copying_a_folder_whose_archive_lists_dot_dot_ends(app_with_a_crafted_archive):
    """F5 on a folder holding the archive's `..` copies what it really holds and names what
    it left out — the copy used to walk round the mounts for as long as memory lasted."""
    app = app_with_a_crafted_archive
    app.focus_row("crafted.zip")
    app.press("Return")
    _wait_until(lambda: "top.txt" in app.panel_files(0), "never entered the archive")

    app.focus_row("dir")
    app.press("F5")
    dialog = app.wait_for_dialog("Copy files")
    app.click("Copy", root=dialog)

    said = '"dir/.." was not copied: the archive or the server gave it a name no file can have'
    _wait_until(lambda: app.find("label", said) is not None, "nothing named what was left out")
    app.wait_for_operations_done()
    assert sorted(os.listdir(app.path("dir"))) == ["a.txt"]
    with open(app.path("dir", "a.txt")) as fh:
        assert fh.read() == "a"


# --- network locations --------------------------------------------------------
#
# A share is mounted with gvfs and walked into through the FUSE path that comes back,
# exactly as an archive is. The transport here is `localtest://`, a backend that ships
# with gvfs and serves local files: it needs no server, no credentials and no new
# dependency, while being a network location in every way this application cares about —
# a scheme that is not `file`, a mount under $XDG_RUNTIME_DIR/gvfs, and a mount that can
# be disconnected.
#
# Most of these go through the **network menu**, which is a row of buttons so that it can
# be driven from here. The path entry, which also takes an address, can be reached too —
# through Ctrl+L, see `App.go_to` — and has tests of its own at the end of this file.


def _localtest_can_be_mounted():
    """Whether a gvfs share can get a local path here.

    The same two conditions as `_archives_can_be_opened`, and for the same reason: the
    backend has to exist, and gvfsd-fuse has to be able to own $XDG_RUNTIME_DIR/gvfs.
    """
    if not any(
        os.path.exists(p)
        for p in ("/usr/libexec/gvfsd-localtest", "/usr/lib/gvfs/gvfsd-localtest")
    ):
        return False

    runtime = os.environ.get("XDG_RUNTIME_DIR", "")
    on_our_own_bus = f"unix:path={runtime}/bus" not in os.environ.get(
        "DBUS_SESSION_BUS_ADDRESS", ""
    )
    return not (on_our_own_bus and runtime == f"/run/user/{os.getuid()}")


NEEDS_GVFS = pytest.mark.skipif(
    not _localtest_can_be_mounted(),
    reason="a gvfs share cannot be mounted here: either the localtest backend is missing, "
           "or the login session holds $XDG_RUNTIME_DIR/gvfs and this bus is not its own. "
           "Run under tests/gui/wayland-session.sh or x11-session.sh: they give the bus a "
           "runtime directory of its own",
)

# The temporary homes live in /tmp, so a share of /tmp is a share that holds them.
SHARE = "localtest:///tmp"
# What `remote::server_of` remembers for any of it: the mount, which is the server.
SHARE_SERVER = "localtest:///"


@NEEDS_KEYBOARD
@NEEDS_GVFS
def test_an_address_typed_as_the_destination_is_mounted_and_copied_onto():
    with App(files=["alpha.txt"], dirs=["subdir"]) as app:
        app.focus_row("alpha.txt")
        app.press("F5")
        dialog = app.wait_for_dialog("Copy files")
        app.type_into(_destination_field(app, dialog), f"localtest://{app.home}/subdir/")
        _verdict_says(app, dialog, "The server is connected first, when the button is pressed")
        app.click("Copy", root=dialog)
        _wait_until(lambda: app.exists("subdir", "alpha.txt"), "nothing reached the share", timeout=30)


@pytest.fixture
def app_on_a_share():
    """An application that already knows one server, reachable from the network menu."""
    instance = App(
        files=["alpha.txt", "beta.txt"],
        dirs=["subdir"],
        settings={"recent-servers": f"['{SHARE}']"},
    )
    try:
        yield instance
    finally:
        instance.close()


def _open_the_share(app, side=0):
    """Goes to the share through the network menu, and waits until the panel is there."""
    app.open_network_menu(side)
    app.click_network_item(SHARE)

    for _ in range(40):
        time.sleep(0.5)
        if app.panel_path(side).startswith("localtest://"):
            return
    raise AssertionError(
        f"the panel never reached the share; it says {app.panel_path(side)!r}"
    )


@NEEDS_GVFS
def test_the_network_menu_opens_a_server():
    """One click on a remembered server mounts it and shows what is on it.

    The share is /tmp, which is where the temporary home of this very test lives — so
    finding that home in the listing is proof the panel is really reading the share. The
    panel is sorted newest first: /tmp holds whatever else the machine keeps there, and by
    name enough folders came before the home to push it below the rows the list realizes.
    """
    with App(
        settings={"recent-servers": f"['{SHARE}']", "sort-left": "('modified', true)"},
    ) as app:
        # The newest there, whatever other runs of the tests are putting beside it.
        os.utime(app.home)
        _open_the_share(app)

        home = os.path.basename(app.home)
        for _ in range(20):
            time.sleep(0.5)
            if home in app.panel_files(0, timeout=1):
                return
        raise AssertionError(f"the share does not show {home}: {app.panel_files(0)[:10]}")


@NEEDS_GVFS
def test_a_bookmark_on_a_share_not_mounted_is_shown_and_mounts_it():
    """A bookmark whose address has no path yet — the share is not mounted — is in the menu
    under the name it was given, and picking it mounts the share and goes there. It used
    to be left out without a word."""
    with App(bookmarks=[(f"localtest://{tempfile.gettempdir()}", "Shared")]) as app:
        assert "Shared" in app.open_bookmarks_menu("Shared")
        app.click_bookmark("Shared")
        _wait_until(
            lambda: app.panel_path(0).startswith("localtest://"),
            f"the share was never reached: {app.panel_path(0)!r}",
            timeout=30,
        )


def test_a_bookmark_opens_its_folder_and_one_gone_says_so():
    """Each item of the bookmarks menu is a button that leads where it says — named by the
    bookmark's own name or else its folder's. One on a folder gone used to do nothing at
    all when picked; it says so now, as a path typed into the entry does."""
    with App(dirs=["work"]) as app:
        work, gone = app.path("work"), app.path("gone")
        app.write_bookmarks([(f"file://{work}", "Work"), (f"file://{gone}", None)])
        assert app.open_bookmarks_menu("gone")[-2:] == ["Work", "gone"]
        app.click_bookmark("Work")
        _wait_for_path(app, work)

        app.open_bookmarks_menu("gone")
        app.click_bookmark("gone")
        assert app.find("label", "Not found: " + gone) is not None
        assert app.panel_files(0, timeout=1), "the panel was emptied"


def test_the_bookmarks_menu_follows_the_file():
    """A bookmark another program adds — Nautilus writes the same file — shows without a
    restart: the file is watched. It used to be read once, at startup."""
    with App(dirs=["first", "second"]) as app:
        app.write_bookmarks([(f"file://{app.path('first')}", None)])
        assert "first" in app.open_bookmarks_menu("first")
        app.write_bookmarks(
            [(f"file://{app.path('first')}", None), (f"file://{app.path('second')}", "Second")]
        )
        _wait_until(
            lambda: "Second" in app.open_bookmarks_menu("first"),
            "the bookmark added was never shown",
        )


@NEEDS_GVFS
def test_a_share_is_shown_as_its_address(app_on_a_share):
    """The FUSE mount point says nothing to anyone; the address says where you are."""
    app = app_on_a_share
    _open_the_share(app)

    shown = app.panel_path(0)
    assert shown == SHARE, f"shown as {shown!r}"
    assert "/gvfs/" not in shown, f"the mount point leaked into the UI: {shown!r}"


@NEEDS_GVFS
def test_a_visited_server_is_remembered_in_the_network_menu(app_on_a_share):
    """Going to a share puts the server in the menu, whichever way the panel got there.

    The seeded address names a folder on the server; what is remembered is the server
    itself, so that walking around inside a share does not fill the menu with a dozen
    near-identical addresses.
    """
    app = app_on_a_share
    assert app.open_network_menu(0) == [SHARE, app.CONNECT_ITEM], "the menu starts seeded"

    _open_the_share(app)

    items = app.open_network_menu(0)
    assert items[0] == SHARE_SERVER, f"the server was not remembered first: {items}"
    assert items[-1] == app.CONNECT_ITEM, f"the connect item moved: {items}"


@NEEDS_GVFS
def test_a_mounted_share_is_offered_among_the_volumes(app_on_a_share):
    """A share the session holds belongs in the dropdown, with a way to disconnect it.

    Everything gvfs mounts lands under /run, which the volume list used to drop wholesale
    — so a server the user was already connected to was invisible to this application.
    """
    app = app_on_a_share
    _open_the_share(app)

    for _ in range(20):
        time.sleep(0.5)
        if app.volume_label(0) == "localtest":
            return
    raise AssertionError(
        f"the dropdown does not name the share: {app.volume_label(0)!r}"
    )


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_writing_past_the_cache_is_greyed_out_onto_a_share(app_on_a_share):
    """Onto a gvfs location the "past the cache" switch is there but cannot be turned on.

    gvfsd-fuse already hands every write to its backend as it is made, so the option would
    do nothing; the tooltip, which is also the switch's name, says so.
    """
    app = app_on_a_share
    _open_the_share(app, side=1)

    # Opening the menu may have moved the focus to the right panel.
    for _ in range(2):
        try:
            app.focus_row("alpha.txt", limit=6)
            break
        except AssertionError:
            app.press("Tab")
    app.press("F5")
    dialog = app.wait_for_dialog("Copy files")
    _unfold_options(app, dialog, "Copy options")

    why = "Not needed here: this location is written to directly, without the cache"
    assert app.find("label", why, root=dialog, depth=DIALOG_DEPTH)
    assert not _sensitive(_option(app, dialog, DIRECT_WRITE))

    app.click("Cancel", root=dialog)


@NEEDS_GVFS
def test_there_is_no_parent_row_at_the_root_of_a_share():
    """The top of a share is a top, like the root of the filesystem.

    Without this ".." leads to the gvfs directory, which lists every mount in the session
    under a raw name and is not anywhere the user has been.

    The root is reached by remembering it rather than by walking up to it: the menu is
    the one way into a share that a test can drive.
    """
    with App(files=["alpha.txt"], settings={"recent-servers": f"['{SHARE_SERVER}']"}) as app:
        app.open_network_menu(0)
        app.click_network_item(SHARE_SERVER)

        for _ in range(40):
            time.sleep(0.5)
            if app.panel_path(0) == SHARE_SERVER:
                break
        else:
            raise AssertionError(f"never reached the share root: {app.panel_path(0)!r}")

        # The share is the local filesystem, so its root holds what / holds. Only the
        # rows on screen are in the accessible tree — a `GtkColumnView` realizes no
        # others — so this waits for one from the top of the list.
        app.wait_for_file_in_panel("bin", timeout=30)
        assert ".." not in app.panel_files(0), "the share root offers a way further up"


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_deleting_on_a_server_warns_that_it_is_permanent(app_on_a_share):
    """There is no wastebasket on a server, and the confirmation has to say so.

    Deciding by location rather than by trying is what lets the dialog be honest *before*
    the user agrees to it.
    """
    app = app_on_a_share
    _open_the_share(app)
    _into_the_home_on_the_share(app)
    app.wait_for_file_in_panel("alpha.txt")

    app.focus_row("alpha.txt")
    app.press("F8")

    # libadwaita's alert, a window named by its heading.
    dialog = app.wait_for_dialog('Delete the file "alpha.txt" permanently?')
    assert app.find("label", "There is no wastebasket here, so it cannot be brought back.", root=dialog)

    app.click("Cancel", root=dialog)
    assert app.exists("alpha.txt"), "the file went away despite the cancellation"


def _into_the_home_on_the_share(app, *inner):
    """Takes the left panel to the test's home — or a folder in it — through the share.

    Typed rather than walked to. The share is /tmp, which holds whatever the machine has
    put there, and the home sorts among it: past the rows on screen, or past the dozen the
    cursor is walked through. That is how these tests began failing on a /tmp that had
    filled up with other work's folders, nothing in the application having changed.
    """
    target = "/".join([SHARE, os.path.basename(app.home), *inner])
    app.go_to(target)
    for _ in range(40):
        if app.panel_path(0) == target:
            return
        time.sleep(0.25)
    raise AssertionError(f"never reached {target!r}; the panel says {app.panel_path(0)!r}")


def _share_subdir_on_the_left(app, then_switch=True):
    """Left panel: the test's subdir, reached through the share. Right panel active,
    unless `then_switch` is false.

    The share is /tmp and the test's home lives in it, so what the left panel shows is
    the very subdir the test can check on disk — while every operation onto it goes
    through the localtest backend, not through a local path.
    """
    _open_the_share(app)
    before = app.panel_files(0)
    _into_the_home_on_the_share(app, "subdir")
    app.wait_for_new_listing(before, timeout=20)
    if then_switch:
        app.press("Tab")


def _wait_until(condition, what, timeout=10):
    end = time.monotonic() + timeout
    while True:
        try:
            if condition():
                return
        except GLib.Error as error:
            # What it looked at went while it was read: not yet, and looked at again.
            if not gone(error, below_root=True):
                raise
        assert time.monotonic() < end, what
        time.sleep(0.1)


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_creating_a_folder_on_a_share(app_on_a_share):
    """F7 on a gvfs location: made by the backend, asynchronously."""
    app = app_on_a_share
    _share_subdir_on_the_left(app, then_switch=False)

    app.press("F7")
    dialog = app.wait_for_dialog("Create a new folder")
    app.type_into(app.find("text", root=dialog), "from the server")
    app.click("Create", root=dialog)

    _wait_until(lambda: os.path.isdir(app.path("subdir", "from the server")), "the folder never appeared")
    app.wait_for_dialog_closed("Create a new folder")


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_the_refresh_button_shows_what_changed_on_a_share(app_on_a_share):
    """A folder on a server is not watched — a monitor there is a round trip on the main
    thread — so what another program puts there shows once the panel reads it again: by
    the panel's button, or by Ctrl+R in the panel with the keyboard."""
    app = app_on_a_share
    _share_subdir_on_the_left(app, then_switch=False)
    _wait_for_files(app, [".."])

    with open(app.path("subdir", "first.txt"), "w") as fh:
        fh.write("from elsewhere")
    time.sleep(1.5)
    assert "first.txt" not in app.panel_files(0), "the share is watched: this proves nothing"
    app.refresh(0)
    app.wait_for_file_in_panel("first.txt", side=0)

    with open(app.path("subdir", "second.txt"), "w") as fh:
        fh.write("from elsewhere")
    app.press("r", mods=["ctrl"])
    app.wait_for_file_in_panel("second.txt", side=0)


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_the_md5_results_name_a_folder_on_a_share_by_its_address(app_on_a_share):
    """As the panel does: they gave the path of gvfs's mount, which says nothing to anyone."""
    app = app_on_a_share
    with open(app.path("local.txt"), "w") as f:
        f.write("content")
    _share_subdir_on_the_left(app)
    app.wait_for_file_in_panel("local.txt", side=1)
    app.focus_row("local.txt")
    app.press("F5")
    dialog = app.wait_for_dialog("Copy files")
    _unfold_options(app, dialog, "Copy options")
    _flip_option(app, dialog, CHECKSUMS)
    app.click("Copy", root=dialog)

    app.find("label", "Checksums match: 1 file", timeout=30)
    app.click("Show", depth=POPOVER_DEPTH)
    results = app.wait_for_dialog("Checksum verification result")
    address = "/".join([SHARE, os.path.basename(app.home), "subdir"])
    assert app.find("label", f"Target directory: {address}", root=results, depth=DIALOG_DEPTH)


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_renaming_on_a_share(app_on_a_share):
    """F2 on a gvfs location is g_file_set_display_name.

    Through FUSE it was a rename(2), which gvfsd-fuse turns into g_file_move — refused by
    mtp within a folder, and a download plus an upload on gphoto2.
    """
    app = app_on_a_share
    with open(app.path("subdir", "old.txt"), "w") as f:
        f.write("content")
    _share_subdir_on_the_left(app, then_switch=False)

    app.focus_row("old.txt")
    app.press("F2")
    dialog = app.wait_for_dialog("Rename the file")
    app.type_into(app.find("text", root=dialog), "new.txt")
    app.click("Rename", root=dialog)

    _wait_until(lambda: app.exists("subdir", "new.txt"), "the file was never renamed")
    assert not app.exists("subdir", "old.txt")
    with open(app.path("subdir", "new.txt")) as f:
        assert f.read() == "content"


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_deleting_on_a_share_really_deletes(app_on_a_share):
    """F8 on a gvfs location, confirmed: gone, through the backend."""
    app = app_on_a_share
    os.mkdir(app.path("subdir", "doomed"))
    with open(app.path("subdir", "doomed", "inner.txt"), "w") as f:
        f.write("x")
    _share_subdir_on_the_left(app, then_switch=False)

    app.focus_row("doomed")
    app.press("F8")
    dialog = app.wait_for_dialog('Delete the folder "doomed" permanently?')
    app.click("Delete permanently", root=dialog)

    _wait_until(lambda: not app.exists("subdir", "doomed"), "the folder is still there")


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_copying_onto_a_share_goes_through_its_backend(app_on_a_share):
    """F5 onto a gvfs location writes through GIO.

    It used to write through the FUSE mount and rename into place at the end, and that
    rename is g_file_move inside gvfsd-fuse — which mtp refuses, so every copy onto a
    phone failed with EIO. localtest takes a move happily, so this cannot show that
    failure; it shows the copy going through the backend and landing whole.
    """
    app = app_on_a_share
    _share_subdir_on_the_left(app)

    app.focus_row("beta.txt")
    app.press("F5")
    dialog = app.wait_for_dialog("Copy files")
    app.click("Copy", root=dialog)

    _wait_for_copy_to_close_itself_as(app, "beta.txt")
    with open(app.path("subdir", "beta.txt")) as f:
        assert f.read() == "beta.txt"
    assert os.listdir(app.path("subdir")) == ["beta.txt"]


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_replacing_a_file_on_a_share(app_on_a_share):
    """"Replace" onto a gvfs location: the old content goes, nothing is left beside it."""
    app = app_on_a_share
    with open(app.path("subdir", "beta.txt"), "w") as f:
        f.write("old content")
    _share_subdir_on_the_left(app)

    app.focus_row("beta.txt")
    app.press("F5")
    dialog = app.wait_for_dialog("Copy files")
    app.click("Copy", root=dialog)
    conflict = app.wait_for_dialog(FILE_THERE)
    app.click("Replace", root=conflict)

    # For a moment there is none: the old one is put aside, and the new one not in its place yet.
    _wait_until(
        lambda: _read(app, "subdir", "beta.txt") == "beta.txt",
        "the file on the share was never replaced",
    )
    app.wait_for_operations_done()
    assert os.listdir(app.path("subdir")) == ["beta.txt"]


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_a_folder_is_moved_onto_a_share_and_back_whole():
    """F6 takes an original away only while its copy is seen to be there, which on a server is
    looked up in the listings of the copy's folders: of a big folder every file has to be found
    in them. Ctrl+Z goes the other way."""
    names = [f"{n:02}.txt" for n in range(40)]
    with App(
        files={**{f"tree/{name}": name for name in names}, "tree/deep/er/last.txt": "last"},
        dirs=["subdir", "tree/empty"],
        links={"tree/link": "00.txt"},
        settings={"recent-servers": f"['{SHARE}']"},
    ) as app:
        everything = sorted([*names, "deep", "empty", "link"])
        there, here = app.path("subdir", "tree"), app.path("tree")
        _share_subdir_on_the_left(app)
        app.focus_row("tree")
        app.press("F6")
        _confirm_move(app)
        _wait_until(lambda: not os.path.exists(here), "the folder was never moved", timeout=30)
        assert sorted(os.listdir(there)) == everything
        assert _read(app, "subdir", "tree", "deep", "er", "last.txt") == "last"
        assert os.readlink(os.path.join(there, "link")) == "00.txt"

        _undo(app)
        _wait_until(lambda: not os.path.exists(there), "the folder never came back", timeout=30)
        assert sorted(os.listdir(here)) == everything
        assert _read(app, "tree", "39.txt") == "39.txt"


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_a_replacement_on_a_share_stopped_halfway_keeps_the_old_file():
    """"Replace" on a share, cancelled in the middle of the file.

    A gvfs backend completes a file whatever is done about its stream: the copy left a
    piece of the new file in the place, and nothing of the old one.
    """
    old = "the old content, all of it"
    with App(
        files={"gamma.log": "", "subdir/gamma.log": old},
        copy_limit=COPY_LIMIT,
        settings={"recent-servers": f"['{SHARE}']"},
    ) as app:
        with open(app.path("gamma.log"), "wb") as handle:
            handle.truncate(BIG)
        _share_subdir_on_the_left(app)

        app.focus_row("gamma.log")
        app.press("F5")
        dialog = app.wait_for_dialog("Copy files")
        app.click("Copy", root=dialog)
        conflict = app.wait_for_dialog(FILE_THERE)
        app.click("Replace", root=conflict)
        app.click_operation("Pause", GAMMA_COPY)
        app.click_operation("Cancel the operation", GAMMA_COPY)
        app.wait_for_operations_done()

        with open(app.path("subdir", "gamma.log")) as f:
            assert f.read(100) == old
        assert os.listdir(app.path("subdir")) == ["gamma.log"]


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_moving_onto_a_share_and_back(app_on_a_share):
    """F6 onto a gvfs location and back again.

    A share is a filesystem of its own (`id::filesystem` says `localtest:`), so the move
    is a copy through the backend followed by removing the source — decided by GIO now,
    where `st_dev` used to see every gvfs mount as one device with the local disk's FUSE.
    """
    app = app_on_a_share
    _share_subdir_on_the_left(app)

    app.focus_row("beta.txt")
    app.press("F6")
    _confirm_move(app)

    for _ in range(100):
        if app.exists("subdir", "beta.txt") and not app.exists("beta.txt"):
            break
        time.sleep(0.1)
    else:
        raise AssertionError("beta.txt never moved onto the share")
    with open(app.path("subdir", "beta.txt")) as f:
        assert f.read() == "beta.txt"


@NEEDS_GVFS
def test_unmounting_a_share_takes_the_panel_home():
    """A panel standing on a share that goes away must not be left sitting on it.

    What this cannot check is the half that needed fixing: the handler asks whether the
    panel is under the mount, and it used to ask about the mount's *default location*
    rather than its root. Those are the same path for every backend that can be mounted
    here — only sftp puts its default location deeper, at the remote home, so only there
    did a panel at `sftp://host/` or `sftp://host/home` survive the unmount. That case is
    checked by hand against a real server; this guards the mechanism around it.
    """
    with App(files=["alpha.txt"], settings={"recent-servers": f"['{SHARE_SERVER}']"}) as app:
        app.open_network_menu(0)
        app.click_network_item(SHARE_SERVER)

        for _ in range(40):
            time.sleep(0.5)
            if app.panel_path(0).startswith("localtest://"):
                break
        else:
            raise AssertionError(f"never reached the share: {app.panel_path(0)!r}")

        subprocess.run(["gio", "mount", "-u", SHARE_SERVER], check=False, timeout=30)

        for _ in range(40):
            time.sleep(0.5)
            if app.panel_path(0) == app.home:
                return
        raise AssertionError(
            f"the panel stayed on the unmounted share: {app.panel_path(0)!r}"
        )


def test_forgetting_a_server_drops_it_from_the_menu():
    """The button on a row removes that server and leaves the others alone.

    Needs no gvfs: nothing is mounted, the list is just a setting. Both panels follow it,
    because they watch the setting rather than rebuilding when their own menu opens.
    """
    seeded = "['sftp://alpha/', 'sftp://beta/', 'sftp://gamma/']"
    with App(files=["x.txt"], settings={"recent-servers": seeded}) as app:
        assert app.open_network_menu(0) == ["alpha", "beta", "gamma", app.CONNECT_ITEM]

        app.forget_network_server("beta")

        # The menu stays open, so the row simply goes
        _wait_until(
            lambda: app.network_menu_items() == ["alpha", "gamma", app.CONNECT_ITEM],
            f"the menu holds {app.network_menu_items()}",
        )
        assert app.open_network_menu(1) == ["alpha", "gamma", app.CONNECT_ITEM]


def test_forgetting_every_server_leaves_the_menu_usable():
    """The last one out must not take the way to a new server with it."""
    with App(files=["x.txt"], settings={"recent-servers": "['sftp://only/']"}) as app:
        assert app.open_network_menu(0) == ["only", app.CONNECT_ITEM]

        app.forget_network_server("only")

        _wait_until(
            lambda: app.network_menu_items() == [app.CONNECT_ITEM],
            f"the menu holds {app.network_menu_items()}",
        )


def test_the_network_menu_offers_connecting_when_nothing_is_remembered(app):
    """On a fresh profile the menu holds exactly one thing: the way to a server.

    Needs no gvfs: nothing is mounted here. It earns its place by what it caught — the
    menu button took its accessible name from the items inside it, so a screen reader
    announced the button as "Connect to server…", and with servers in the list as
    all of them run together. The name is pinned in the markup now.
    """
    assert app.open_network_menu(0) == ["Connect to server…"]

    buttons = [
        button
        for button in app.find_all("toggle button", root=app.main_window())
        if button.get_name() == app.NETWORK_BUTTON
    ]
    assert len(buttons) == 2, "each panel has a network button, named after itself"


@NEEDS_GVFS
def test_the_connect_dialog_opens_from_the_menu(app_on_a_share):
    """The last item of the menu is the way to somewhere new."""
    app = app_on_a_share
    app.open_network_menu(0)
    app.click_network_item(app.CONNECT_ITEM)

    dialog = app.wait_for_dialog("Connect to a server")
    app.click("Cancel", root=dialog)


# --- the path entry ------------------------------------------------------------
#
# Reached through Ctrl+L: nothing over AT-SPI gives the entry the keyboard, but once it
# has it, text set over AT-SPI and an Enter sent through XTEST do what typing would.


def _wait_for_path(app, expected, side=0):
    for _ in range(20):
        if app.panel_path(side) == expected:
            return
        time.sleep(0.25)
    raise AssertionError(f"the panel says {app.panel_path(side)!r}, not {expected!r}")


@NEEDS_KEYBOARD
def test_a_relative_path_is_read_against_the_panel(app):
    """Not against the directory the process was started in, which is what it used to be."""
    app.go_to("subdir")
    _wait_for_path(app, os.path.join(app.home, "subdir"))


@NEEDS_KEYBOARD
def test_dot_dot_and_tilde_in_the_path_entry(app):
    app.go_to("subdir")
    _wait_for_path(app, os.path.join(app.home, "subdir"))

    app.go_to("..")
    _wait_for_path(app, app.home)

    # The trailing slash goes, so this is the same place and the same history entry.
    app.go_to("~/subdir/")
    _wait_for_path(app, os.path.join(app.home, "subdir"))


@NEEDS_KEYBOARD
def test_a_typed_path_to_a_file_shows_it_in_its_folder(app):
    """A file is not opened: the panel goes to its folder and puts the cursor on it."""
    app.go_to("subdir")
    _wait_for_path(app, os.path.join(app.home, "subdir"))

    app.go_to(os.path.join(app.home, "gamma.log"))
    _wait_for_path(app, app.home)
    for _ in range(20):
        if app.focused_row() == "gamma.log":
            return
        time.sleep(0.25)
    raise AssertionError(f"the cursor is on {app.focused_row()!r}")


@NEEDS_KEYBOARD
def test_a_typed_path_that_leads_nowhere_stays_and_says_so(app):
    """The text is left to be corrected, and a toast says why; Escape puts back the folder.

    It used to be put back at once and in silence, so a typo looked like the entry
    ignoring Enter.
    """
    app.go_to("nope")
    assert app.find("label", "Not found: " + os.path.join(app.home, "nope")) is not None
    assert app.panel_path(0) == "nope"

    app.press("Escape")
    _wait_for_path(app, app.home)


@NEEDS_KEYBOARD
def test_a_folder_that_would_not_open_is_not_a_step_back():
    """The panel goes back from a folder it may not read, and the history with it: Alt+←
    then leads where the panel was before, at once. The folder stayed in the history, and
    the first Alt+← led to where the panel already stood."""
    with App(dirs=["sub", "locked"], modes={"locked": 0o000}) as app:
        app.focus_row("sub")
        app.press("Return")
        _wait_for_path(app, app.path("sub"))
        app.focus_row("..")
        app.press("Return")
        _wait_for_path(app, app.home)

        app.focus_row("locked")
        app.press("Return")
        _wait_until(
            lambda: app.find_all("label", root=app.main_window(), depth=POPOVER_DEPTH)
            and any("locked" in (label.get_name() or "")
                    for label in app.find_all("label", root=app.main_window(), depth=POPOVER_DEPTH)),
            "nothing said the folder would not open",
        )
        _wait_for_path(app, app.home)

        app.press("Left", mods=["alt"])
        _wait_for_path(app, app.path("sub"))


@NEEDS_KEYBOARD
def test_a_slash_in_the_list_starts_a_path(app):
    app.press("slash")
    _wait_for_path(app, "/")

    # The first closes the completion's list of what is in "/", the second the entry.
    app.press("Escape")
    app.press("Escape")
    _wait_for_path(app, app.home)


@NEEDS_KEYBOARD
def test_tab_completes_a_name_and_keeps_the_panel(app):
    """Tab belongs to the entry while a path is typed: it completes, and the panel stays."""
    app.press("l", mods=["ctrl"])
    app.type_into(app.path_entry(0), "sub")
    app.press("Tab")
    _wait_for_path(app, "subdir/")

    app.press("Return")
    _wait_for_path(app, os.path.join(app.home, "subdir"))


@NEEDS_KEYBOARD
def test_tab_walks_the_names_when_they_disagree():
    """Tab goes as far as the names agree; then it walks the rows, each shown in the entry,
    and Enter goes to the one it is on."""
    with App(files=["report-1.txt", "report-2.txt"]) as app:
        app.press("l", mods=["ctrl"])
        app.type_into(app.path_entry(0), "rep")
        app.press("Tab")
        _wait_for_path(app, "report-")

        # No further to go: the first press picks the first row, the second the next.
        app.press("Tab")
        app.press("Tab")
        _wait_for_path(app, "report-2.txt")

        # A file: the panel shows it in its folder, with the cursor on it.
        app.press("Return")
        for _ in range(20):
            if app.focused_row() == "report-2.txt":
                return
            time.sleep(0.25)
        raise AssertionError(f"the cursor is on {app.focused_row()!r}")


@NEEDS_KEYBOARD
@NEEDS_ARCHIVES
def test_a_typed_path_through_an_archive_opens_it(app_with_archive):
    """`backup.zip/sub` is how the entry shows that folder, so it has to lead there too."""
    app = app_with_archive
    app.go_to(os.path.join(app.home, "backup.zip", "sub"))

    for _ in range(30):
        time.sleep(0.5)
        if "inner.txt" in app.panel_files(0, timeout=0.5):
            break
    else:
        raise AssertionError(f"never reached the folder in the archive: {app.panel_files(0)}")
    assert app.panel_path(0) == os.path.join(app.home, "backup.zip", "sub")


@NEEDS_KEYBOARD
@NEEDS_GVFS
def test_completion_reads_a_share_through_its_address(app_on_a_share):
    """The address the entry shows is completed as it would be gone to: on the mount."""
    app = app_on_a_share
    _open_the_share(app)

    home = f"{SHARE}/{os.path.basename(app.home)}"
    app.press("l", mods=["ctrl"])
    app.type_into(app.path_entry(0), f"{home}/sub")
    app.press("Tab")
    _wait_for_path(app, f"{home}/subdir/")


@NEEDS_KEYBOARD
@NEEDS_GVFS
def test_an_address_typed_into_the_path_entry_is_mounted(app_on_a_share):
    app = app_on_a_share
    app.go_to(SHARE)
    for _ in range(40):
        time.sleep(0.5)
        if app.panel_path(0) == SHARE:
            break
    else:
        raise AssertionError(f"the panel never reached the share: {app.panel_path(0)!r}")

    # What the entry shows is an address, not a path; edited, it still leads somewhere.
    inside = f"{SHARE}/{os.path.basename(app.home)}/subdir"
    app.go_to(inside)
    for _ in range(20):
        time.sleep(0.5)
        if app.panel_path(0) == inside:
            return
    raise AssertionError(f"the panel says {app.panel_path(0)!r}, not {inside!r}")


# --- breadcrumbs ---------------------------------------------------------------


def _wait_for_files(app, expected, side=0):
    for _ in range(20):
        if app.panel_files(side, timeout=1) == expected:
            return
        time.sleep(0.25)
    raise AssertionError(f"the panel shows {app.panel_files(side)}, not {expected}")


@NEEDS_KEYBOARD
def test_breadcrumbs_lead_up_and_keep_the_way_back_down():
    """Each folder on the path is a button; going up keeps the ones below on the row.

    The buttons sit deeper than SEARCH_DEPTH reaches — a stack, a scrolled window and its
    viewport stand between them and the panel.
    """
    with App(dirs=["top/middle"], settings={"path-breadcrumbs": "true"}) as app:
        # Typing still works: Ctrl+L brings the entry to the front, and Enter puts the
        # buttons back.
        app.go_to(os.path.join(app.home, "top", "middle"))
        _wait_for_files(app, [".."])

        app.click("top", depth=POPOVER_DEPTH)
        _wait_for_files(app, ["..", "middle"])

        app.click("middle", depth=POPOVER_DEPTH)
        _wait_for_files(app, [".."])


def test_the_path_shows_as_buttons_by_default():
    """Unless the preferences say otherwise, each panel's path is a row of buttons — the
    home folder's last — and the entry is out of sight until Ctrl+L asks for it."""
    with App(files=["alpha.txt"], settings={"path-breadcrumbs": None}) as app:
        home = os.path.basename(app.home)
        crumbs = [
            button
            for button in app.find_all("push button", depth=POPOVER_DEPTH)
            if button.get_name() == home
        ]
        assert len(crumbs) == 2, f"{len(crumbs)} buttons name the home folder, not one a panel"
        for side in (0, 1):
            with pytest.raises(AssertionError, match="no path entry"):
                app.path_entry(side)


# --- the history of visited folders ---------------------------------------------


def _read_history(app):
    with open(app.history_file()) as fh:
        return fh.read()


def _wait_for_no_history_file(app):
    for _ in range(40):
        if not os.path.exists(app.history_file()):
            return
        time.sleep(0.25)
    raise AssertionError(f"the history is still there: {_read_history(app)}")


@NEEDS_KEYBOARD
def test_a_visited_folder_is_kept_in_the_history():
    """The write waits a moment after a visit; closing the window does not wait for it."""
    with App(files=["visited/inside.txt"]) as app:
        app.go_to(app.path("visited"))
        app.wait_for_file_in_panel("inside.txt")

        code, _ = app.close_window_gracefully()
        assert code == 0
        assert f"'{app.path('visited')}'" in _read_history(app)


@NEEDS_KEYBOARD
def test_with_the_history_off_nothing_is_written():
    with App(files=["visited/inside.txt"], settings={"save-history": "false"}) as app:
        app.go_to(app.path("visited"))
        app.wait_for_file_in_panel("inside.txt")

        app.close_window_gracefully()
        assert not os.path.exists(app.history_file())


def test_turning_the_history_off_erases_it():
    with App(history=["/somewhere/visited"]) as app:
        assert "/somewhere/visited" in _read_history(app)
        app.set_setting("save-history", "false")
        _wait_for_no_history_file(app)


def test_a_history_left_behind_while_it_was_off_is_erased_at_startup():
    """Off means not kept anywhere — a file from before the switch was turned off included."""
    with App(history=["/somewhere/visited"], settings={"save-history": "false"}) as app:
        _wait_for_no_history_file(app)


# --- the history window ---------------------------------------------------------


def _open_history(app):
    """Opens the history window through its action: menu items have no accessible name."""
    app.activate_action("history")
    return app.wait_for_dialog("History")


def _wait_for_labels(app, window, check, complaint):
    """Waits until the text in the window satisfies `check`, and returns it."""
    for _ in range(40):
        labels = [
            node.get_name()
            for node in app.find_all("label", root=window, depth=POPOVER_DEPTH)
        ]
        if check(labels):
            return labels
        time.sleep(0.25)
    raise AssertionError(f"{complaint}: {labels}")


def test_the_history_window_lists_and_forgets_places():
    with App(history=["/somewhere/visited", "/elsewhere/other"]) as app:
        window = _open_history(app)
        _wait_for_labels(
            app, window,
            lambda labels: {"visited", "/somewhere/visited", "other"} <= set(labels),
            "the places are not listed",
        )

        # Each row's button is named after its place, as the network menu's are.
        app.click('Remove "visited" from the history', root=window, depth=POPOVER_DEPTH)
        _wait_for_labels(
            app, window,
            lambda labels: "visited" not in labels and "other" in labels,
            "the place was not forgotten",
        )


@NEEDS_KEYBOARD
def test_the_history_window_opens_a_place_in_the_panel():
    """Enter in the search opens the place at the top, and the window goes."""
    with App(files=["target/inside.txt"], history=["~/target", "/elsewhere/other"]) as app:
        window = _open_history(app)
        app.type_into(app.find("entry", root=window, depth=POPOVER_DEPTH), "targ")
        app.press("Return")
        app.wait_for_dialog_closed("History")
        app.wait_for_file_in_panel("inside.txt")


def test_clearing_the_history_asks_first():
    with App(history=["/somewhere/visited"]) as app:
        window = _open_history(app)
        app.click("Clear History…", root=window, depth=POPOVER_DEPTH)
        # The question is drawn inside the history window, an AdwWindow: it has no window
        # of its own there, and is found from the application.
        app.click("Clear", root=app.app_root(), depth=POPOVER_DEPTH)
        _wait_for_labels(
            app, window, lambda labels: "No History" in labels, "the history is still there"
        )
        _wait_for_no_history_file(app)


def test_the_history_window_says_when_the_history_is_off():
    with App(settings={"save-history": "false"}) as app:
        window = _open_history(app)
        _wait_for_labels(
            app, window, lambda labels: "History Is Off" in labels, "nothing says it is off"
        )


@NEEDS_KEYBOARD
def test_ctrl_shift_h_opens_the_history_and_leaves_the_hidden_files_alone(app):
    """Ctrl+H toggles the hidden files, and must not take Ctrl+Shift+H for itself."""
    app.press("h", mods=["ctrl", "shift"])
    app.wait_for_dialog("History")
    assert ".hidden" not in app.panel_files(0)


# --- the history in the path entry ---------------------------------------------


def _wait_for_completion_row(app, label):
    for _ in range(40):
        labels = [
            node.get_name()
            for node in app.find_all("label", root=app.main_window(), depth=POPOVER_DEPTH)
        ]
        if label in labels:
            return
        time.sleep(0.25)
    raise AssertionError(f"no row {label!r} among {labels}")


@NEEDS_KEYBOARD
def test_a_visited_folder_is_offered_by_its_name():
    """The last word is looked for in the folder's own name, wherever the folder is."""
    with App(files=["deep/inner/target/inside.txt"], history=["~/deep/inner/target"]) as app:
        target = app.path("deep", "inner", "target")
        app.press("l", mods=["ctrl"])
        app.type_into(app.path_entry(0), "targ")
        # The name, and after it where it is.
        _wait_for_completion_row(app, f" — {target}")

        # The arrows show the row in the entry; Enter goes there at once.
        app.press("Down")
        _wait_for_path(app, target + "/")
        app.press("Return")
        app.wait_for_file_in_panel("inside.txt")


@NEEDS_KEYBOARD
def test_a_visited_folder_is_written_out_as_it_is_typed():
    """As Firefox writes out an address: up to the slash, selected, and Enter goes there."""
    with App(files=["deep/inner/inside.txt", "dexter/x.txt"], history=["~/deep/inner"]) as app:
        app.press("l", mods=["ctrl"])
        app.press("d")
        _wait_for_path(app, "deep/")

        # Backspace takes back what was written out, and does not write it out again.
        app.press("BackSpace")
        _wait_for_path(app, "d")
        app.press("e")
        _wait_for_path(app, "deep/")

        app.press("Return")
        app.wait_for_file_in_panel("inner")


@NEEDS_KEYBOARD
def test_a_whole_name_typed_is_not_written_out_past():
    """`proj` is a folder of its own, whatever `proj-old` has been visited."""
    with App(files=["proj/a.txt", "proj-old/b.txt"], history=["~/proj-old"]) as app:
        app.press("l", mods=["ctrl"])
        app.press("p")
        _wait_for_path(app, "proj-old/")
        for letter in "roj":
            app.press(letter)
        _wait_for_path(app, "proj")

        app.press("Return")
        app.wait_for_file_in_panel("a.txt")


@NEEDS_KEYBOARD
def test_escape_after_the_arrows_puts_back_what_was_typed(app):
    """As in Firefox: the first Escape gives back the text, the second leaves the entry."""
    app.press("l", mods=["ctrl"])
    app.type_into(app.path_entry(0), "su")
    _wait_for_completion_row(app, "subdir")

    app.press("Down")
    _wait_for_path(app, "subdir/")
    app.press("Escape")
    _wait_for_path(app, "su")
    app.press("Escape")
    _wait_for_path(app, app.home)


# --- the journal of file operations --------------------------------------------


def _do_the_four_operations(app):
    """F7, F2, F6 and F8 into the wastebasket, one after another, in the `app` fixture."""
    _create_folder(app, "fresh")

    app.focus_row("beta.txt")
    app.press("F2")
    dialog = app.wait_for_dialog("Rename the file")
    app.type_into(app.find("text", root=dialog), "beta2.txt")
    app.click("Rename", root=dialog)
    _wait_until(lambda: app.exists("beta2.txt"), "the file was never renamed")

    # The right panel into subdir, so that F6 has somewhere to go.
    app.press("Tab")
    app.enter("subdir")
    app.press("Tab")
    app.focus_row("gamma.log")
    app.press("F6")
    _confirm_move(app)
    _wait_until(lambda: app.exists("subdir", "gamma.log"), "the file was never moved")

    # The cursor stays where the move left it, below alpha.txt.
    app.press("Home")
    app.focus_row("alpha.txt")
    app.press("F8")
    app.click("Delete", root=app.app_root())
    _wait_until(lambda: not app.exists("alpha.txt"), "the file was never deleted")
    # Gone, and the operation not over yet: the window, closed now, may ask about it.
    app.wait_for_operations_done()


@NEEDS_KEYBOARD
def test_file_operations_are_kept_in_the_journal(app):
    _do_the_four_operations(app)

    code, _ = app.close_window_gracefully()
    assert code == 0
    with open(app.operations_file()) as fh:
        journal = fh.read()
    for kind in ("'create-folder'", "'rename'", "'move'", "'trash'"):
        assert kind in journal, f"no {kind} in {journal}"
    # Titled as the panel showed them.
    assert f"'{app.path('beta2.txt')}'" in journal


@NEEDS_KEYBOARD
def test_with_the_history_off_no_journal_is_written():
    with App(
        files=["alpha.txt", "beta.txt", "gamma.log"],
        dirs=["subdir"],
        settings={"save-history": "false"},
    ) as app:
        _do_the_four_operations(app)
        app.close_window_gracefully()
        assert not os.path.exists(app.operations_file())


# --- undo -----------------------------------------------------------------------


def _undo(app):
    """Ctrl+Z, once what it undoes is over for the application too.

    A file is where it was moved to a moment before the application hears that the move is
    done and journals it, and a key pressed in between comes first: "Nothing to undo", as a
    slow CI machine said."""
    app.wait_for_operations_done()
    app.press("z", mods=["ctrl"])


def _rename(app, old, new):
    app.focus_row(old)
    app.press("F2")
    dialog = app.wait_for_dialog("Rename the file")
    app.type_into(app.find("text", root=dialog), new)
    app.click("Rename", root=dialog)
    _wait_until(lambda: app.exists(new), "the file was never renamed")


def _create_folder(app, name):
    """F7 through the toolbar, and the keyboard back in the left list afterwards."""
    app.click("F7 Folder")
    dialog = app.wait_for_dialog("Create a new folder")
    app.type_into(app.find("text", root=dialog), name)
    app.click("Create", root=dialog)
    app.wait_for_dialog_closed("Create a new folder")
    _wait_until(lambda: app.exists(name), "the folder was never created")
    app.wait_for_file_in_panel(name)
    # The dialog was opened by a click over AT-SPI, and when it goes the list does not
    # always have the keyboard back in time — the cursor then walks nowhere. Tab twice is
    # the window's own way back to the left panel, with the cursor where it was.
    app.press("Tab")
    app.press("Tab")
    _wait_until(lambda: app.focused_row() is not None, "the list never got the keyboard back")


def _right_panel_into_subdir(app):
    app.press("Tab")
    app.enter("subdir")
    app.press("Tab")


@NEEDS_KEYBOARD
def test_ctrl_z_undoes_a_rename(app):
    _rename(app, "beta.txt", "beta2.txt")
    _undo(app)
    _wait_until(lambda: app.exists("beta.txt"), "the rename was never undone")
    assert not app.exists("beta2.txt")


@NEEDS_KEYBOARD
def test_ctrl_z_goes_past_a_move_that_moved_nothing(app):
    """A move into a folder it may not write to moves nothing. It was journalled all the
    same, and Ctrl+Z after it answered each time that there was nothing to undo, and never
    came to the rename before it."""
    _rename(app, "beta.txt", "beta2.txt")
    _gamma_bound_for_subdir(app)
    os.chmod(app.path("subdir"), 0o555)
    try:
        app.press("F6")
        _confirm_move(app)
        assert app.find("label", "Nothing was moved") is not None
        assert app.exists("gamma.log")
        # Not `_undo`: a move that failed stays in the operations' list, and the toast comes
        # after the journal.
        app.press("z", mods=["ctrl"])
        _wait_until(lambda: app.exists("beta.txt"), "Ctrl+Z never came to the rename")
    finally:
        os.chmod(app.path("subdir"), 0o755)


@NEEDS_KEYBOARD
def test_f2_left_alone_renames_nothing_and_an_edit_loses_the_spaces_at_its_ends():
    """Enter on the name as it came renames nothing: trimmed first, "report " became
    "report". Edited, it is trimmed, as Nautilus trims it."""
    with App(files=["report ", "other.txt"]) as app:
        app.focus_row("report ")
        app.press("F2")
        dialog = app.wait_for_dialog("Rename the file")
        app.press("Return")
        app.wait_for_dialog_closed("Rename the file")
        time.sleep(1)
        assert app.exists("report "), "the name left alone was trimmed"
        assert not app.exists("report")

        app.focus_row("other.txt")
        app.press("F2")
        dialog = app.wait_for_dialog("Rename the file")
        app.type_into(app.find("text", root=dialog), " notes.txt ")
        app.press("Return")
        _wait_until(lambda: app.exists("notes.txt"), "the edited name never arrived trimmed")


@NEEDS_KEYBOARD
def test_ctrl_z_removes_a_new_folder_only_while_it_is_empty(app):
    _create_folder(app, "empty")
    _undo(app)
    _wait_until(lambda: not app.exists("empty"), "the new folder was never removed")

    _create_folder(app, "full")
    with open(app.path("full", "inside.txt"), "w") as fh:
        fh.write("keep me")
    _undo(app)
    time.sleep(2)
    assert app.exists("full", "inside.txt"), "undoing took a folder with something in it"


@NEEDS_KEYBOARD
def test_another_window_keeps_what_ctrl_z_undoes(app):
    """A window opened while another is up shares its journal: Ctrl+Z undoes the folder
    the first one made, whichever window the key goes to.

    Each new window used to read the journal from the disk over what the process held:
    this session's operations, which Ctrl+Z walks back, went with it — and so did whatever
    had not been written yet, and the numbering of operations began afresh.
    """
    _create_folder(app, "made")
    app.open_another_window()
    _undo(app)
    _wait_until(lambda: not app.exists("made"), "Ctrl+Z found nothing to undo in the other window")


@NEEDS_KEYBOARD
@NEEDS_TEST_TRASH
def test_the_menu_works_in_the_window_left_when_another_has_closed(app):
    """The menu's actions were the last window's to open: once that one was closed, in the other
    the preferences, the history, "About" and a toast's "Undo" did nothing."""
    app.open_another_window()
    windows = app.app_root().get_child_count()
    newest = app.app_root().get_child_at_index(windows - 1)
    app.click("Close", root=newest)
    _wait_until(lambda: app.app_root().get_child_count() < windows, "the window never closed")

    for action, title in [("preferences", "Preferences"), ("history", "History")]:
        app.activate_action(action)
        app.wait_for_dialog(title)
        app.press("Escape")
        app.wait_for_dialog_closed(title)

    app.focus_row("alpha.txt")
    app.press("F8")
    app.click("Delete", root=app.app_root())
    _wait_until(lambda: not app.exists("alpha.txt"), "the file was never deleted")
    app.click("Undo", depth=POPOVER_DEPTH)
    _wait_until(lambda: app.exists("alpha.txt"), "the toast's button put nothing back")


# --- what other programs hand over -------------------------------------------------


def test_a_folder_handed_over_opens_in_the_active_panel_of_the_window_there_is():
    """`grustyfm <folder>`, which "Open with" and a folder's default application run, with
    the application up: no second window, the active panel goes there."""
    with App(files=["inner/a.txt"]) as app:
        windows = len(app.window_titles())
        app.open_paths(app.path("inner"))
        _wait_until(lambda: app.panel_path(0) == app.path("inner"), "the panel stayed home")
        assert app.panel_path(1) == app.home
        assert len(app.window_titles()) == windows


@NEEDS_KEYBOARD
def test_a_file_handed_over_is_shown_in_its_folder_with_the_cursor_on_it():
    with App(files=["inner/a.txt", "inner/b.txt"]) as app:
        app.open_paths(app.path("inner", "b.txt"))
        _wait_until(lambda: app.panel_path(0) == app.path("inner"), "the panel stayed home")
        _wait_until(lambda: app.focused_row() == "b.txt", "the cursor is not on the file")


@NEEDS_KEYBOARD
def test_two_places_handed_over_go_to_the_two_panels_and_the_keyboard_stays_left():
    with App(files=["one/a.txt", "two/b.txt"]) as app:
        app.open_paths(app.path("one", "a.txt"), app.path("two", "b.txt"))
        _wait_until(lambda: app.panel_path(1) == app.path("two"), "the right panel stayed")
        _wait_until(lambda: app.panel_path(0) == app.path("one"), "the left panel stayed")
        _wait_until(lambda: app.focused_row() == "a.txt", "the keyboard left the left panel")


FILE_MANAGER = "org.freedesktop.FileManager1"


def test_the_preferences_make_it_the_file_manager_and_give_that_back():
    """The switch is the default for folders, a service file for the bus to start it by
    and the name held; and off, all three given back. All of it in the temporary home: the
    tests' bus never reads the service file, and the developer's own stays as it was."""
    with App(file_manager="installed") as app:
        assert app.bus_name_owner(FILE_MANAGER) is None
        app.activate_action("preferences")
        window = app.wait_for_dialog("Preferences")
        switch = app.find("check box", "Default file manager", root=window, depth=40)
        switch.do_action(0)
        _wait_until(app.folders_open_in_it, "folders do not open in it")
        _wait_until(lambda: os.path.exists(app.file_manager_service()), "no service file")

        # There, and empty, a moment before it is written.
        def service():
            with open(app.file_manager_service()) as fh:
                return fh.read()

        _wait_until(lambda: "grustyfm' --gapplication-service" in service(), "not the service's text")
        _wait_until(lambda: app.bus_name_owner(FILE_MANAGER) is not None, "the name is not held")
        switch.do_action(0)
        _wait_until(lambda: not app.folders_open_in_it(), "folders still open in it")
        _wait_until(lambda: not os.path.exists(app.file_manager_service()), "the file stayed")
        _wait_until(lambda: app.bus_name_owner(FILE_MANAGER) is None, "the name is still held")


@NEEDS_KEYBOARD
def test_show_in_folder_shows_the_file_with_the_cursor_and_marks_the_others_beside_it():
    """A browser's "Show in folder" is FileManager1's ShowItems: the folder in the active
    panel, the cursor on the first, the others there marked — and no window of its own."""
    with App(files=["inner/a.txt", "inner/b.txt", "inner/c.txt"], file_manager="default") as app:
        _wait_until(lambda: app.bus_name_owner(FILE_MANAGER) is not None, "the name is not held")
        windows = len(app.window_titles())
        app.file_manager_call("ShowItems", [app.path("inner", "b.txt"), app.path("inner", "c.txt")])
        _wait_until(lambda: app.panel_path(0) == app.path("inner"), "the panel stayed home")
        _wait_until(lambda: app.focused_row() == "b.txt", "the cursor is not on the file")
        _wait_until(lambda: app.marked_rows(0) == ["c.txt"], "the other file is not marked")
        assert len(app.window_titles()) == windows


def test_the_file_managers_show_folders_and_properties_are_served():
    with App(files=["inner/a.txt"], file_manager="default") as app:
        _wait_until(lambda: app.bus_name_owner(FILE_MANAGER) is not None, "the name is not held")
        app.file_manager_call("ShowFolders", [app.path("inner")])
        _wait_until(lambda: app.panel_path(0) == app.path("inner"), "the panel stayed home")
        app.file_manager_call("ShowItemProperties", [app.path("inner", "a.txt")])
        app.wait_for_dialog('Properties of "a.txt"')


@NEEDS_KEYBOARD
def test_ctrl_z_leaves_a_file_that_took_the_new_folders_place(app):
    """Undoing a new folder deletes a folder and nothing else: `g_file_delete` took a file
    that had come to stand under its name since, and for good."""
    _create_folder(app, "fresh")
    os.rmdir(app.path("fresh"))
    with open(app.path("fresh"), "w") as handle:
        handle.write("somebody's file")
    _undo(app)
    assert app.find("label", '"fresh" is not a folder any more', root=app.app_root()) is not None
    with open(app.path("fresh")) as handle:
        assert handle.read() == "somebody's file"


@NEEDS_KEYBOARD
def test_ctrl_z_moves_back(app):
    _right_panel_into_subdir(app)
    app.focus_row("gamma.log")
    app.press("F6")
    _confirm_move(app)
    _wait_until(lambda: app.exists("subdir", "gamma.log"), "the file was never moved")

    _undo(app)
    _wait_until(lambda: app.exists("gamma.log"), "the move was never undone")
    assert not app.exists("subdir", "gamma.log")


@NEEDS_KEYBOARD
def test_ctrl_z_puts_a_renamed_move_back_under_its_name(app):
    """F6 to a path ending in another name, then Ctrl+Z: the file comes back under the name
    it had — it used to come back under the new one."""
    app.focus_row("gamma.log")
    app.press("F6")
    dialog = app.wait_for_dialog("Move files")
    app.type_into(_destination_field(app, dialog), app.path("subdir", "renamed.log"))
    _verdict_says(app, dialog, 'Under the name "renamed.log"')
    _wait_until(lambda: _sensitive(app.find("push button", "Move", root=dialog)), "still greyed")
    app.click("Move", root=dialog)
    _wait_until(lambda: app.exists("subdir", "renamed.log"), "the file was never moved")

    _undo(app)
    _wait_until(lambda: app.exists("gamma.log"), "the move was never undone under the old name")
    assert not app.exists("subdir", "renamed.log")
    assert not app.exists("renamed.log")


@NEEDS_KEYBOARD
def test_ctrl_z_puts_what_was_moved_out_of_the_results_back_into_each_folder():
    """A search's results hold files of many folders. Undoing their move used to take back
    only those of the first one's folder, and to count the whole move undone."""
    with App(files={"one/a.txt": "a", "two/b.txt": "b"}, dirs=["dest"]) as app:
        app.press("Tab")
        app.focus_row("dest")
        app.press("Return")
        _wait_for_path(app, app.path("dest"), side=1)
        app.press("Tab")
        app.search("*.txt")
        app.focus_row("a.txt")
        app.mark_current_row()
        app.mark_current_row()
        app.press("F6")
        _confirm_move(app)
        _wait_until(
            lambda: app.exists("dest", "a.txt") and app.exists("dest", "b.txt"),
            "the found files were never moved",
        )

        _undo(app)
        _wait_until(
            lambda: app.exists("one", "a.txt") and app.exists("two", "b.txt"),
            "the files did not go back each into its own folder",
        )
        assert not app.exists("dest", "a.txt")
        assert not app.exists("dest", "b.txt")


def _one_name_from_the_results(app, key, button, title):
    """Two files called a.txt, out of a search's results, marked both and sent into dest by
    `key` — F5 or F6 — through its dialog: what the window of refusals then says."""
    app.press("Tab")
    app.focus_row("dest")
    app.press("Return")
    _wait_for_path(app, app.path("dest"), side=1)
    app.press("Tab")
    app.search("*.txt")
    app.focus_row("a.txt")
    app.mark_current_row()
    app.mark_current_row()
    app.press(key)
    dialog = app.wait_for_dialog(title)
    app.click(button, root=dialog)
    return app.wait_for_dialog("Move error" if key == "F6" else "Copy error")


def _read(app, *parts):
    """What the file holds, or None while it is not there."""
    try:
        with open(app.path(*parts)) as handle:
            return handle.read()
    except FileNotFoundError:
        return None


@NEEDS_KEYBOARD
def test_two_files_of_one_name_out_of_the_results_are_not_moved_one_over_the_other():
    """Two files of one name, from two folders, moved into one: the second was renamed over
    the first, and the first was gone for good. The first goes, the other stays, and the
    window of refusals says why before the move."""
    with App(files={"one/a.txt": "one", "two/a.txt": "two"}, dirs=["dest"]) as app:
        refusal = _one_name_from_the_results(app, "F6", "Move", "Move files")
        reason = (
            'Several of the items are called "a.txt", and the target folder can hold only one of that name: '
            'the first of them is moved, the others stay where they are. Rename them first, or move them '
            'into another folder.'
        )
        assert app.find("label", reason, root=refusal) is not None

        _wait_until(lambda: _read(app, "dest", "a.txt") in ("one", "two"), "nothing was moved")
        moved = _read(app, "dest", "a.txt")
        stayed = "two" if moved == "one" else "one"
        assert not app.exists(moved, "a.txt")
        assert _read(app, stayed, "a.txt") == stayed


@NEEDS_KEYBOARD
def test_two_files_of_one_name_out_of_the_results_are_not_copied_one_over_the_other():
    """The same with F5: the copy of the second went over the copy of the first, and the
    journal counted both."""
    with App(files={"one/a.txt": "one", "two/a.txt": "two"}, dirs=["dest"]) as app:
        refusal = _one_name_from_the_results(app, "F5", "Copy", "Copy files")
        reason = (
            'Several of the items are called "a.txt", and the target folder can hold only one of that name: '
            'the first of them is copied, the others are not. Rename them first, or copy them into another '
            'folder.'
        )
        assert app.find("label", reason, root=refusal) is not None

        _wait_until(lambda: _read(app, "dest", "a.txt") in ("one", "two"), "nothing was copied")
        app.wait_for_operations_done()
        assert os.listdir(app.path("dest")) == ["a.txt"]
        assert (_read(app, "one", "a.txt"), _read(app, "two", "a.txt")) == ("one", "two")


@NEEDS_KEYBOARD
def test_ctrl_z_takes_back_a_copy_but_not_what_it_replaced(app):
    """The fresh copy goes; the file the copy replaced stays, with what the copy put there."""
    with open(app.path("subdir", "beta.txt"), "w") as fh:
        fh.write("old content")
    _right_panel_into_subdir(app)
    app.focus_row("alpha.txt")
    app.mark_current_row()
    app.mark_current_row()
    app.press("F5")
    dialog = app.wait_for_dialog("Copy files")
    app.click("Copy", root=dialog)
    conflict = app.wait_for_dialog(FILE_THERE)
    app.click("Replace", root=conflict)
    _wait_until(lambda: app.exists("subdir", "alpha.txt"), "the copy never arrived")
    app.wait_for_operations_done()

    _undo(app)
    _wait_until(lambda: not app.exists("subdir", "alpha.txt"), "the copy was never taken back")
    with open(app.path("subdir", "beta.txt")) as fh:
        assert fh.read() == "beta.txt", "undoing took away what the copy had replaced"
    assert app.exists("alpha.txt"), "undoing touched the source"

    # One was not brought back, and that is said, there and in the history.
    stays = '"beta.txt" stays as it is: the copy replaced what was there, or merged into it'
    _wait_until(lambda: app.find("label", stays) is not None, "nothing said what was left as it was")
    app.press("h", mods=["ctrl", "shift"])
    history = app.wait_for_dialog("History")
    _wait_until(
        lambda: any("Undone in part" in (label.get_name() or "") for label in app.find_all("label", root=history)),
        "the history calls it undone altogether",
    )


@NEEDS_KEYBOARD
def test_ctrl_z_keeps_a_copied_folder_worked_on_since(app_with_tree):
    """A copy changed since it was made is somebody's work: undoing the copy leaves it whole,
    and says so. It used to go, a week's work in it."""
    app = app_with_tree
    dialog = _copy_into_dest(app, "tree")
    app.click("Copy", root=dialog)
    _wait_until(lambda: app.exists("dest", "tree", "inner.txt"), "the copy never arrived")
    app.wait_for_operations_done()
    with open(app.path("dest", "tree", "inner.txt"), "a") as fh:
        fh.write(", worked on")

    _undo(app)
    kept = 'The folder "tree" is kept: something in it has been changed since it was copied'
    _wait_until(lambda: app.find("label", kept) is not None, "nothing said the copy was kept")
    assert _read(app, "dest", "tree", "inner.txt") == "inner, worked on"
    assert app.lexists("dest", "tree", "link.txt"), "undoing took part of the copy away"


@NEEDS_KEYBOARD
def test_a_copy_is_not_undone_once_its_original_was_moved_over_it(app_with_tree):
    """F5, then F6 of the same folder over its copy: what is there now is the original, the
    same as the copy to the last date. Undoing the copy deleted it, and it was nowhere else."""
    app = app_with_tree
    dialog = _copy_into_dest(app, "tree")
    app.click("Copy", root=dialog)
    _wait_until(lambda: app.exists("dest", "tree", "inner.txt"), "the copy never arrived")
    app.wait_for_operations_done()
    app.focus_row("tree")
    app.press("F6")
    _confirm_move(app)
    app.click("Replace", root=app.wait_for_dialog(FOLDER_THERE))
    _wait_until(lambda: not app.exists("tree"), "the folder was never moved")
    app.wait_for_operations_done()

    def offered():
        window = _open_history(app)
        _wait_for_labels(app, window, lambda labels: 'Copied "tree"' in labels, "no copy in the history")
        names = [
            button.get_name() or ""
            for button in app.find_all("push button", root=window, depth=POPOVER_DEPTH)
        ]
        app.press("Escape")
        app.wait_for_dialog_closed("History")
        return [name for name in names if name.startswith("Undo: ")]

    offers = offered()
    assert len(offers) == 1 and "Copied" not in offers[0], offers
    _undo(app)
    _wait_until(lambda: app.exists("tree", "inner.txt"), "Ctrl+Z never moved the folder back")
    assert not app.exists("dest", "tree")


@NEEDS_KEYBOARD
def test_a_folder_that_would_not_go_after_its_files_is_said_to_be_empty():
    """F6 out of a folder closed to writing: the files of "tree" go once they are copied, and
    "tree" itself cannot. It was said that the original was there whole."""
    with App(
        files={"closed/tree/inner.txt": "inner"}, dirs=["dest/tree"], modes={"closed": 0o555}
    ) as app:
        app.press("Tab")
        app.enter("dest")
        app.press("Tab")
        app.enter("closed")
        app.focus_row("tree")
        app.press("F6")
        _confirm_move(app)
        app.click("Merge", root=app.wait_for_dialog(FOLDER_THERE))
        said = "\n".join(_texts(app, app.wait_for_dialog("Move error")))
        folder, copy = app.path("closed", "tree"), app.path("dest", "tree")
        assert f'The files were moved, but the folder "{folder}" could not be removed' in said, said
        assert f'There are no files left in it: all of them are now in "{copy}".' in said, said
        app.press("Escape")
        app.wait_for_dialog_closed("Move error")
        assert os.listdir(folder) == []
        assert _read(app, "dest", "tree", "inner.txt") == "inner"


@NEEDS_KEYBOARD
@pytest.mark.skipif(not os.path.isdir("/dev/shm"), reason="no /dev/shm here")
def test_ctrl_z_after_a_move_that_left_an_empty_folder_deletes_nothing():
    """F5 onto another disk, F6 over that copy, and the original gives up its files but not its
    folder. That was no move, for the journal, and Ctrl+Z went on to the F5: the copy it
    deleted, for good, was the only one."""
    shm = tempfile.mkdtemp(dir="/dev/shm", prefix="grustyfm-test-")
    try:
        with App(files={"closed/tree/x.txt": "the only one"}, modes={"closed": 0o555}) as app:
            app.press("Tab")
            app.go_to(shm)
            app.press("Tab")
            app.enter("closed")
            for key, title, button in (("F5", "Copy files", "Copy"), ("F6", "Move files", "Move")):
                app.focus_row("tree")
                app.press(key)
                app.click(button, root=app.wait_for_dialog(title))
                if key == "F6":
                    app.click("Replace", root=app.wait_for_dialog(FOLDER_THERE))
                    app.wait_for_dialog("Move error")
                    app.press("Escape")
                    app.wait_for_dialog_closed("Move error")
                else:
                    app.wait_for_file_in_panel("tree", side=1)
                    app.wait_for_operations_done()
            assert not app.exists("closed", "tree", "x.txt")

            # Not `_undo`: a move that could not take its source away stays in the operations' list.
            app.press("z", mods=["ctrl"])
            app.click("Merge", root=app.wait_for_dialog(FOLDER_THERE))
            _wait_until(lambda: os.listdir(shm) == [], "the move was never undone")
            assert _read(app, "closed", "tree", "x.txt") == "the only one"
            assert app.find("label", "Move undone: 1 item put back", depth=POPOVER_DEPTH)

            app.press("z", mods=["ctrl"])
            said = 'The copy "tree" is not there any more, so there is nothing to take away'
            assert app.find("label", said, depth=POPOVER_DEPTH)
            assert _read(app, "closed", "tree", "x.txt") == "the only one"
    finally:
        shutil.rmtree(shm, ignore_errors=True)


@NEEDS_KEYBOARD
@NEEDS_TEST_TRASH
def test_ctrl_z_puts_back_from_the_wastebasket(app):
    app.focus_row("alpha.txt")
    app.press("F8")
    app.click("Delete", root=app.app_root())
    _wait_until(lambda: not app.exists("alpha.txt"), "the file was never deleted")

    _undo(app)
    _wait_until(lambda: app.exists("alpha.txt"), "the file never came back")
    with open(app.path("alpha.txt")) as fh:
        assert fh.read() == "alpha.txt"


@NEEDS_KEYBOARD
@NEEDS_TEST_TRASH
def test_the_toast_after_a_deletion_undoes_it(app):
    app.focus_row("alpha.txt")
    app.press("F8")
    app.click("Delete", root=app.app_root())
    _wait_until(lambda: not app.exists("alpha.txt"), "the file was never deleted")

    app.click("Undo", depth=POPOVER_DEPTH)
    _wait_until(lambda: app.exists("alpha.txt"), "the toast's button put nothing back")


def _trashed(app):
    """The names in the test's wastebasket, the home trash."""
    files = app.trash_files()
    return sorted(os.listdir(files)) if os.path.isdir(files) else []


# Sixty at two a second are half a minute, of which a test waits for a few seconds: a slow CI
# machine takes that long to get as far as the pause.
SIXTY = [f"f{number:02}.txt" for number in range(60)]


def _all_sixty_into_the_wastebasket(app):
    app.press("a", mods=["ctrl"])
    app.press("F8")
    app.click("Delete", root=app.wait_for_dialog("Delete 60 items?"))


def _counted(app, says):
    """The list says how many of the sixty it has done, in a line that holds `says`."""
    _wait_until(
        lambda: any(says in text and " of 60" in text for text in _labels_in_the_list(app)),
        f"the list has no line with {says!r}",
    )


@NEEDS_KEYBOARD
@NEEDS_TEST_TRASH
def test_f8_is_an_operation_that_pauses_and_stops_and_ctrl_z_puts_back_what_went():
    """F8 goes in the operations' list: counted, held by "Pause", stopped by "Cancel". What
    went by then is in the wastebasket and in the journal, and Ctrl+Z brings back just that —
    an operation of its own, called what it does.

    It went on with nothing on screen and no way to stop it, and nothing of it was noted until
    the last file had gone."""
    with App(files=SIXTY, entry_pace=2) as app:
        _all_sixty_into_the_wastebasket(app)
        title = "Moving 60 items to the wastebasket"
        buttons = app.open_operations()
        assert f"Cancel the operation: {title}" in buttons, buttons
        assert not any(name.startswith("Details:") for name in buttons), buttons
        _counted(app, " in the wastebasket")

        # Eight, for the undoing of them to last until the list is looked at.
        _wait_until(lambda: len(_trashed(app)) >= 8, "the files are not going")
        app.click_operation("Pause", title)
        time.sleep(0.7)
        held = len(_trashed(app))
        time.sleep(1.5)
        assert held < 60, "the deletion was over before the pause"
        assert len(_trashed(app)) == held, "the deletion went on through the pause"

        app.click_operation("Cancel the operation", title)
        app.wait_for_operations_done()
        gone = _trashed(app)
        assert len(gone) < 60, "nothing was left to stop"
        assert sorted(gone + [name for name in SIXTY if app.exists(name)]) == SIXTY
        said = f"Moving to the wastebasket stopped: {len(gone)} of 60 moved"
        _wait_until(lambda: said in _labels_in_the_list(app), "no toast said how far it got")

        # Open, the list takes the keys; it goes a moment after the last operation.
        _wait_until(lambda: app.operations_button() is None, "the operations' list never went")
        app.press("z", mods=["ctrl"])
        buttons = app.open_operations()
        assert any(name.startswith("Cancel the operation: Restoring ") for name in buttons), buttons
        _wait_until(lambda: all(app.exists(name) for name in SIXTY), "not all came back", timeout=60)
        assert _trashed(app) == []


@NEEDS_KEYBOARD
@NEEDS_TEST_TRASH
def test_closing_the_window_in_the_middle_of_f8_asks_and_keeps_what_went_in_the_journal():
    """The window closed at once, and what had gone into the wastebasket by then was noted
    nowhere: neither Ctrl+Z nor the history knew of it."""
    with App(files=SIXTY, entry_pace=2) as app:
        _all_sixty_into_the_wastebasket(app)
        _wait_until(lambda: len(_trashed(app)) >= 2, "nothing went into the wastebasket")
        app.request_close()
        question = app.wait_for_dialog("File operations are still going on")
        app.click("Stop and Close", root=question)
        code, output = app.wait_for_exit()
        assert code == 0, f"the application exited with {code}:\n{output}"
        gone = _trashed(app)
        assert 2 <= len(gone) < 60, f"{len(gone)} of the 60 went"
        with open(app.operations_file()) as fh:
            journal = fh.read()
        noted = [name for name in SIXTY if f"/{name}'" in journal]
        assert noted == gone, f"the journal has {noted}"


@NEEDS_KEYBOARD
@NEEDS_TEST_TRASH
def test_closing_the_window_right_after_f8_waits_for_it_and_asks_nothing():
    """Closed as soon as the file was gone, the window asked about a deletion that was over
    the next moment, and stayed there with the question. A quarter of a second passes between
    the two files here, less than an operation is shown after."""
    with App(files=["a.txt", "b.txt"], entry_pace=4) as app:
        app.press("a", mods=["ctrl"])
        app.press("F8")
        app.click("Delete", root=app.wait_for_dialog("Delete 2 items?"))
        _wait_until(lambda: _trashed(app), "nothing went into the wastebasket")
        code, output = app.close_window_gracefully()
        assert code == 0, f"the application exited with {code}:\n{output}"
        assert _trashed(app) == ["a.txt", "b.txt"]
        with open(app.operations_file()) as fh:
            journal = fh.read()
        assert "/a.txt'" in journal and "/b.txt'" in journal, journal


@NEEDS_KEYBOARD
def test_what_f8_could_not_take_is_said_and_then_done_with():
    """The operation fails, and says so in a dialog; read, it leaves the operations' list — a
    warning stayed in the header bar for what had been read already."""
    with App(files=["held/a.txt"]) as app:
        app.enter("held")
        app.wait_for_file_in_panel("a.txt")
        os.chmod(app.path("held"), 0o555)
        try:
            app.focus_row("a.txt")
            app.press("F8")
            app.click("Delete", root=app.wait_for_dialog('Delete the file "a.txt"?'))
            app.click("OK", root=app.wait_for_dialog("Deletion error"))
            app.wait_for_dialog_closed("Deletion error")
            _wait_until(lambda: app.operations_button() is None, "the failure stayed in the header bar")
            assert app.exists("held", "a.txt")
        finally:
            os.chmod(app.path("held"), 0o755)


AROUND_A_DISK = dict(
    files=["project/notes.txt", "project/mnt/readme.txt", "project/mnt/server/kept.txt", "zeta.txt"],
    dirs=["project/mnt/server"], disk="project/mnt/server",
)


@NEEDS_KEYBOARD
def test_a_disk_inside_a_folder_stays_when_the_folder_is_deleted():
    """What was mounted inside a folder went with it: a server's files, all of them. The question
    says that the disk stays, and it does, with the folders it is in; what was around it goes to
    the wastebasket, and comes back."""
    with App(**AROUND_A_DISK) as app:
        app.focus_row("project")
        app.press("F8")
        dialog = app.wait_for_dialog('Delete the folder "project"?')
        assert app.find("label", "The files will be moved to the wastebasket.\n\n"
                        'The disk "server" is connected inside. It will stay, with everything on it.',
                        root=dialog)
        app.click("Delete everything but the disk", root=dialog)
        assert app.find("label", "2 items moved to the wastebasket")
        assert app.exists("project/mnt/server/kept.txt"), "what is on the disk was deleted"
        assert not app.exists("project/notes.txt") and not app.exists("project/mnt/readme.txt")
        assert sorted(_trashed(app)) == ["notes.txt", "readme.txt"]

        app.press("z", mods=["ctrl"])
        _wait_until(lambda: app.exists("project/notes.txt") and app.exists("project/mnt/readme.txt"),
                    "what was around the disk was not put back")


@NEEDS_KEYBOARD
def test_a_disk_is_not_deleted_but_disconnected():
    with App(**AROUND_A_DISK) as app:
        app.go_to(app.path("project/mnt"))
        app.wait_for_file_in_panel("server")
        app.focus_row("server")
        app.press("F8", mods=["shift"])
        assert app.find("label", '"server" was not deleted: a disk or a server is connected there. '
                        "Disconnect it first")
        assert app.exists("project/mnt/server/kept.txt")


@NEEDS_KEYBOARD
@pytest.mark.skipif(not os.path.isdir("/dev/shm"), reason="no /dev/shm here")
def test_a_disk_inside_a_folder_stays_when_the_folder_goes_to_another_disk():
    """F6 onto another disk copies, and then deletes: what was on a disk mounted inside the folder
    was deleted with the rest."""
    shm = tempfile.mkdtemp(dir="/dev/shm", prefix="grustyfm-test-")
    try:
        with App(settings={"move-at-once": "true"}, **AROUND_A_DISK) as app:
            app.press("Tab")
            app.go_to(shm)
            app.press("Tab")
            app.focus_row("project")
            app.press("F6")
            dialog = app.wait_for_dialog('Move the folder "project"?')
            assert app.find("label", 'The disk "server" is connected inside. It will stay, with '
                            "everything on it.", root=dialog)
            app.click("Cancel", root=dialog)
            app.wait_for_dialog_closed('Move the folder "project"?')
            assert app.exists("project/notes.txt") and os.listdir(shm) == []

            app.focus_row("project")
            app.press("F6")
            dialog = app.wait_for_dialog('Move the folder "project"?')
            app.click("Move everything but the disk", root=dialog)
            assert app.find("label", "1 item moved")
            assert app.exists("project/mnt/server/kept.txt"), "what is on the disk was deleted"
            assert not app.exists("project/notes.txt") and not app.exists("project/mnt/readme.txt")
            assert os.path.exists(os.path.join(shm, "project/mnt/readme.txt"))
            assert not os.path.exists(os.path.join(shm, "project/mnt/server"))
    finally:
        shutil.rmtree(shm, ignore_errors=True)


@NEEDS_KEYBOARD
@pytest.mark.parametrize("permanently", [False, True])
def test_what_came_in_the_place_of_what_the_question_is_about_stays(app, permanently):
    """A question may stand open over somebody's lunch: a folder that had come in the place of the
    file it was about went whole for that file."""
    app.focus_row("alpha.txt")
    app.press("F8", mods=["shift"] if permanently else [])
    dialog = app.wait_for_dialog('Delete the file "alpha.txt"' + (" permanently?" if permanently else "?"))
    # The disk's clock goes by ticks, and the look at the file began with the question.
    time.sleep(0.5)
    os.remove(app.path("alpha.txt"))
    os.makedirs(app.path("alpha.txt/work"))
    app.click("Delete permanently" if permanently else "Delete", root=dialog)

    error = app.wait_for_dialog("Deletion error")
    assert app.find("label", f"Could not delete:\n  {app.path('alpha.txt')} — Something else is in its place "
                    "now, and it was not touched", root=error)
    assert os.path.isdir(app.path("alpha.txt/work")), "what had come in its place was deleted"
    assert _trashed(app) == []


@NEEDS_KEYBOARD
def test_shift_f8_deletes_past_the_wastebasket(app):
    app.focus_row("alpha.txt")
    app.press("F8", mods=["shift"])
    dialog = app.wait_for_dialog('Delete the file "alpha.txt" permanently?')
    assert app.find("label", "It will not go to the wastebasket, and it cannot be brought back.", root=dialog)
    app.click("Delete permanently", root=dialog)

    _wait_until(lambda: not app.exists("alpha.txt"), "the file was never deleted")
    assert _trashed(app) == [], "the file went to the wastebasket"
    assert app.find("label", "1 item deleted permanently")


def _sensitive(node):
    import gi
    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi
    return node.get_state_set().contains(Atspi.StateType.SENSITIVE)


def _checked(node):
    import gi
    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi
    return node.get_state_set().contains(Atspi.StateType.CHECKED)


TYPED = {"confirm-permanent-deletion": "true"}


@NEEDS_KEYBOARD
def test_deleting_permanently_can_wait_for_the_name():
    with App(files=["alpha.txt", "beta.txt"], settings=TYPED) as app:
        app.focus_row("alpha.txt")
        app.press("F8", mods=["shift"])
        dialog = app.wait_for_dialog('Delete the file "alpha.txt" permanently?')
        button = app.find("push button", "Delete permanently", root=dialog)
        field = app.find("text", "To confirm, type the name of the file:", root=dialog, depth=DIALOG_DEPTH)
        assert not _sensitive(button), "the deletion may go ahead with nothing typed"

        app.type_into(field, "alpha")
        time.sleep(0.3)
        assert not _sensitive(button), "a name half typed lets the deletion go ahead"
        app.type_into(field, "Alpha.txt")
        time.sleep(0.3)
        assert not _sensitive(button), "a name in another case lets the deletion go ahead"
        app.press("Return")
        time.sleep(0.5)
        assert app.exists("alpha.txt"), "Enter deleted with the name typed wrong"

        app.type_into(field, "alpha.txt")
        _wait_until(lambda: _sensitive(button), "the name typed did not let the deletion go ahead")
        app.press("Return")
        _wait_until(lambda: not app.exists("alpha.txt"), "Enter did not delete with the name typed")
        assert _trashed(app) == [], "the file went to the wastebasket"
        assert app.exists("beta.txt")


@NEEDS_KEYBOARD
def test_deleting_several_permanently_can_wait_for_their_number():
    with App(files=["alpha.txt", "beta.txt", "gamma.log", "delta.txt"], settings=TYPED) as app:
        app.focus_row("alpha.txt")
        for _ in range(3):
            app.mark_current_row()
        app.press("Delete", mods=["shift"])
        dialog = app.wait_for_dialog("Delete 3 items permanently?")
        button = app.find("push button", "Delete permanently", root=dialog)
        field = app.find(
            "text", "To confirm, type how many items are deleted:", root=dialog, depth=DIALOG_DEPTH
        )
        app.type_into(field, "4")
        time.sleep(0.3)
        assert not _sensitive(button), "a wrong number lets the deletion go ahead"
        app.type_into(field, "3")
        _wait_until(lambda: _sensitive(button), "the number typed did not let the deletion go ahead")
        app.click("Delete permanently", root=dialog)
        _wait_until(
            lambda: not any(app.exists(name) for name in ("alpha.txt", "beta.txt", "delta.txt")),
            "the files were never deleted",
        )
        assert app.exists("gamma.log"), "a file that was not marked went too"
        assert _trashed(app) == []


@NEEDS_KEYBOARD
def test_enter_on_the_question_of_deleting_permanently_deletes_nothing(app):
    """Enter cancels, as in Nautilus: Shift+F8 and an Enter in passing used to take the file
    for good. Deleting is the answer's button, picked on purpose."""
    app.focus_row("alpha.txt")
    app.press("F8", mods=["shift"])
    title = 'Delete the file "alpha.txt" permanently?'
    app.wait_for_dialog(title)
    app.press("Return")
    app.wait_for_dialog_closed(title)
    time.sleep(0.5)
    assert app.exists("alpha.txt"), "Enter deleted the file for good"
    assert _trashed(app) == []


@NEEDS_KEYBOARD
def test_without_the_setting_nothing_is_typed(app):
    app.focus_row("alpha.txt")
    app.press("F8", mods=["shift"])
    dialog = app.wait_for_dialog('Delete the file "alpha.txt" permanently?')
    assert _sensitive(app.find("push button", "Delete permanently", root=dialog))
    assert not app.find_all("text", root=dialog, depth=DIALOG_DEPTH), "a field to type into"
    app.press("Escape")


def _deleting(app):
    """The deletion items the open menu shows."""
    return [item.text for item in app.menu_items() if item.text.startswith("Delete")]


@NEEDS_KEYBOARD
def test_shift_turns_the_menus_delete_into_delete_permanently(app):
    """While Shift is held the menu says what Shift+F8 does; it has the keyboard then, and
    passes Shift on."""
    app.focus_row("alpha.txt")
    app.open_context_menu()
    assert _deleting(app) == ["Delete"]
    with app.hold(["shift"]):
        _wait_until(lambda: _deleting(app) == ["Delete permanently"], "Shift left the menu as it was")
    _wait_until(lambda: _deleting(app) == ["Delete"], "the menu still says permanently, Shift let go")

    with app.hold(["shift"]):
        _wait_until(lambda: _deleting(app) == ["Delete permanently"], "Shift left the menu as it was")
        app.click_menu_item("Delete permanently")
    app.wait_for_dialog('Delete the file "alpha.txt" permanently?')
    app.press("Escape")
    app.wait_for_dialog_closed('Delete the file "alpha.txt" permanently?')
    assert app.exists("alpha.txt")


@NEEDS_KEYBOARD
def test_the_f8_buttons_tooltip_says_what_shift_does(app):
    """GTK hands a tooltip on to AT-SPI as the widget's description."""
    button = app.find("push button", "F8 Delete")
    assert button.get_description() == "Move to the wastebasket (F8)"
    with app.hold(["shift"]):
        _wait_until(
            lambda: button.get_description() == "Delete permanently, past the wastebasket (Shift+F8)",
            "the tooltip did not follow Shift",
        )
    _wait_until(lambda: button.get_description() == "Move to the wastebasket (F8)", "the tooltip stayed")


@NEEDS_KEYBOARD
@pytest.mark.skipif(not widget_points_supported(), reason="a button's place on the screen is not known here")
def test_shift_click_on_the_f8_button_deletes_permanently(app):
    app.focus_row("alpha.txt")
    point = app.widget_point(app.find("push button", "F8 Delete"))
    app.mouse_click(point, mods=["shift"])
    title = 'Delete the file "alpha.txt" permanently?'
    app.wait_for_dialog(title)
    app.press("Escape")
    app.wait_for_dialog_closed(title)

    app.mouse_click(point)
    assert app.find("label", "The files will be moved to the wastebasket.", root=app.app_root())
    assert title not in app.window_titles(), "a plain click deleted past the wastebasket"
    app.press("Escape")


@NEEDS_KEYBOARD
@pytest.mark.skipif(not os.path.isdir("/dev/shm"), reason="no /dev/shm here")
def test_where_the_wastebasket_refuses_f8_offers_to_delete_permanently():
    """GLib keeps system mounts out of the wastebasket — /dev/shm is one — and says so with
    "not supported". F8 there used to end in an error with the file still in place."""
    shm = tempfile.mkdtemp(dir="/dev/shm", prefix="grustyfm-test-")
    try:
        for name in ("a.txt", "b.txt"):
            with open(os.path.join(shm, name), "w") as fh:
                fh.write(name)
        with App() as app:
            app.go_to(shm)
            app.wait_for_file_in_panel("a.txt")
            app.focus_row("a.txt")
            app.press("F8")
            app.click("Delete", root=app.app_root())

            dialog = app.wait_for_dialog('Delete the file "a.txt" permanently?')
            assert app.find("label", "There is no wastebasket here, so it cannot be brought back.", root=dialog)
            app.click("Delete permanently", root=dialog)
            _wait_until(lambda: not os.path.exists(os.path.join(shm, "a.txt")), "the file was never deleted")
            assert os.path.exists(os.path.join(shm, "b.txt"))
            assert app.find("label", "1 item deleted permanently")
    finally:
        shutil.rmtree(shm, ignore_errors=True)


@NEEDS_KEYBOARD
@pytest.mark.skipif(not os.path.isdir("/dev/shm"), reason="no /dev/shm here")
def test_a_window_closed_right_after_f8_waits_for_the_answer_about_no_wastebasket():
    """The window closes by itself once a deletion begun a moment ago is over — and closed
    together with the question that deletion ended in: the files stayed, and nobody said so."""
    shm = tempfile.mkdtemp(dir="/dev/shm", prefix="grustyfm-test-")
    try:
        for name in ("a.txt", "b.txt"):
            with open(os.path.join(shm, name), "w") as fh:
                fh.write(name)
        # A third of a second between the two: closing has to be asked for meanwhile.
        with App(entry_pace=3) as app:
            app.go_to(shm)
            app.wait_for_file_in_panel("a.txt")
            app.press("a", mods=["ctrl"])
            app.press("F8")
            app.click("Delete", root=app.wait_for_dialog("Delete 2 items?"))
            # Asked for all the way from one question to the other: under a question it is
            # nothing to the window.
            asked_next = "Delete 2 items permanently?"
            end = time.monotonic() + 10
            while asked_next not in app.window_titles():
                assert time.monotonic() < end, "nothing was asked"
                app.request_close()
                time.sleep(0.02)

            dialog = app.wait_for_dialog(asked_next)
            time.sleep(0.5)
            assert app.proc.poll() is None, "the window closed over the question"
            app.click("Delete permanently", root=dialog)
            code, _ = app.wait_for_exit()
            assert code == 0
            assert os.listdir(shm) == [], "closed before they were deleted"
    finally:
        shutil.rmtree(shm, ignore_errors=True)


@NEEDS_KEYBOARD
@pytest.mark.skipif(not os.path.isdir("/dev/shm"), reason="no /dev/shm here")
def test_undoing_a_copy_made_where_there_is_no_wastebasket_asks_to_delete_it():
    """It used to end in an error with the copy still there, and Ctrl+Z went no further than
    that copy ever after."""
    shm = tempfile.mkdtemp(dir="/dev/shm", prefix="grustyfm-test-")
    copy = os.path.join(shm, "a.txt")
    try:
        with App(files=["a.txt"]) as app:
            app.focus_row("a.txt")
            app.press("F2")
            app.type_into(app.find("text", root=app.wait_for_dialog("Rename the file")), "b.txt")
            app.press("Return")
            _wait_until(lambda: app.exists("b.txt"), "the file was never renamed")
            app.wait_for_file_in_panel("b.txt")

            app.focus_row("b.txt")
            app.press("F5")
            dialog = app.wait_for_dialog("Copy files")
            app.type_into(_destination_field(app, dialog), copy)
            # Judged first: the button is grey until the disk has answered.
            button = app.find("push button", "Copy", root=dialog)
            _wait_until(lambda: _sensitive(button), "the path was never let through")
            app.click("Copy", root=dialog)
            _wait_until(lambda: os.path.exists(copy), "the file was never copied")
            app.wait_for_dialog_closed("Copy files")

            app.press("z", mods=["ctrl"])
            question = app.wait_for_dialog("Undo the copy?")
            assert app.find(
                "label",
                "There is no wastebasket where the copies are, so they will be deleted permanently.",
                root=question,
            ), "the question does not say why it is asked"
            app.press("Escape")
            app.wait_for_dialog_closed("Undo the copy?")
            assert os.path.exists(copy), "the copy went without a yes"

            app.press("z", mods=["ctrl"])
            question = app.wait_for_dialog("Undo the copy?")
            app.click("Delete", root=question)
            _wait_until(lambda: not os.path.exists(copy), "the copy was never deleted")

            # ...and Ctrl+Z goes on to what was done before it.
            app.wait_for_dialog_closed("Undo the copy?")
            assert app.find("label", "Copy undone: 1 copy deleted")
            app.press("z", mods=["ctrl"])
            _wait_until(lambda: app.exists("a.txt"), "Ctrl+Z went no further than the copy")
    finally:
        shutil.rmtree(shm, ignore_errors=True)


@NEEDS_KEYBOARD
@pytest.mark.skipif(not os.path.isdir("/dev/shm"), reason="no /dev/shm here")
def test_undoing_a_copy_that_deletes_it_for_good_can_wait_for_the_name():
    """The setting is about whatever is deleted past the wastebasket, and an undo went by it."""
    shm = tempfile.mkdtemp(dir="/dev/shm", prefix="grustyfm-test-")
    copy = os.path.join(shm, "alpha.txt")
    try:
        with App(files=["alpha.txt"], settings=TYPED) as app:
            app.focus_row("alpha.txt")
            app.press("F5")
            dialog = app.wait_for_dialog("Copy files")
            app.type_into(_destination_field(app, dialog), shm)
            button = app.find("push button", "Copy", root=dialog)
            _wait_until(lambda: _sensitive(button), "the path was never let through")
            app.click("Copy", root=dialog)
            _wait_until(lambda: os.path.exists(copy), "the file was never copied")

            _undo(app)
            question = app.wait_for_dialog("Undo the copy?")
            button = app.find("push button", "Delete", root=question)
            assert not _sensitive(button), "the copy may go with nothing typed"
            field = app.find(
                "text", "To confirm, type the name of the file:", root=question, depth=DIALOG_DEPTH
            )
            app.type_into(field, "alpha.txt")
            _wait_until(lambda: _sensitive(button), "the name typed did not let the copy go")
            app.press("Return")
            _wait_until(lambda: not os.path.exists(copy), "the copy was never deleted")
    finally:
        shutil.rmtree(shm, ignore_errors=True)



@NEEDS_KEYBOARD
@pytest.mark.skipif(not os.path.isdir("/dev/shm"), reason="no /dev/shm here")
def test_a_copy_changed_while_its_deletion_is_asked_about_is_kept():
    """The question about undoing a copy may stand open for an hour: what was changed in the
    copy meanwhile was deleted for good with the "Delete" pressed after it."""
    shm = tempfile.mkdtemp(dir="/dev/shm", prefix="grustyfm-test-")
    copy = os.path.join(shm, "a.txt")
    try:
        with App(files=["a.txt"]) as app:
            app.focus_row("a.txt")
            app.press("F5")
            dialog = app.wait_for_dialog("Copy files")
            app.type_into(_destination_field(app, dialog), copy)
            button = app.find("push button", "Copy", root=dialog)
            _wait_until(lambda: _sensitive(button), "the path was never let through")
            app.click("Copy", root=dialog)
            _wait_until(lambda: os.path.exists(copy), "the file was never copied")
            app.wait_for_operations_done()
            app.press("z", mods=["ctrl"])
            question = app.wait_for_dialog("Undo the copy?")
            with open(copy, "w") as handle:
                handle.write("worked on since")
            app.click("Delete", root=question)
            assert app.find("label", 'The copy "a.txt" is kept: it has been changed since it was made')
            with open(copy) as handle:
                assert handle.read() == "worked on since"
    finally:
        shutil.rmtree(shm, ignore_errors=True)


@NEEDS_KEYBOARD
def test_delete_is_f8_and_shift_delete_is_shift_f8(app):
    """Total Commander's and Nautilus's: Delete into the wastebasket, Shift+Delete past it."""
    app.focus_row("alpha.txt")
    app.press("Delete")
    app.click("Delete", root=app.app_root())
    _wait_until(lambda: _trashed(app) == ["alpha.txt"], "Delete moved nothing to the wastebasket")

    app.press("Home")
    app.focus_row("beta.txt")
    app.press("Delete", mods=["shift"])
    title = 'Delete the file "beta.txt" permanently?'
    app.wait_for_dialog(title)
    app.press("Escape")
    app.wait_for_dialog_closed(title)
    assert app.exists("beta.txt"), "the file went away despite the cancellation"


@NEEDS_KEYBOARD
def test_several_deleted_past_the_wastebasket_are_listed(app):
    app.focus_row("alpha.txt")
    app.mark_current_row()
    app.mark_current_row()
    app.press("F8", mods=["shift"])
    dialog = app.wait_for_dialog("Delete 2 items permanently?")
    assert app.find("label", "alpha.txt", root=dialog, depth=DIALOG_DEPTH)
    assert app.find("label", "beta.txt", root=dialog, depth=DIALOG_DEPTH)
    app.click("Delete permanently", root=dialog)

    _wait_until(
        lambda: not app.exists("alpha.txt") and not app.exists("beta.txt"),
        "the files were never deleted",
    )
    assert _trashed(app) == [], "the files went to the wastebasket"
    assert app.exists("gamma.log"), "a file that was not marked went too"


def _labels_in_the_list(app):
    """The texts of the labels the operations' list and the toasts show."""
    return [label.get_name() or "" for label in app.find_all("label", root=app.app_root(), depth=POPOVER_DEPTH)]


def test_a_permanent_deletion_is_an_operation_that_pauses_and_stops():
    """Shift+F8 deletes in the operations' list, as a copy copies: counted by the entry
    while it goes, held by "Pause", stopped by "Cancel" — and what it did not reach
    stays, a toast saying how far it got. A deletion has no window, so no "Details".

    It used to run on the shared pool with nothing on screen and no way to stop it: a tree
    on a server took minutes, and a few such left no thread to read a folder with.
    """
    files = {f"heap/f{number:03}": "x" for number in range(300)}
    # Half a minute of it, for a slow CI machine to get as far as the pause: see the restore's.
    with App(files=files, entry_pace=10) as app:
        heap = app.path("heap")
        app.focus_row("heap")
        app.press("F8", mods=["shift"])
        dialog = app.wait_for_dialog('Delete the folder "heap" permanently?')
        app.click("Delete permanently", root=dialog)

        buttons = app.open_operations()
        assert 'Cancel the operation: Deleting "heap"' in buttons, buttons
        assert not any(name.startswith("Details:") for name in buttons), buttons
        _wait_until(
            lambda: any(text.startswith("Deleted ") and " of 301" in text for text in _labels_in_the_list(app)),
            "the list does not count what is deleted",
        )

        app.click_operation("Pause", 'Deleting "heap"')
        time.sleep(0.5)
        held = len(os.listdir(heap))
        time.sleep(1.5)
        assert held > 0, "the deletion was over before the pause"
        assert len(os.listdir(heap)) == held, "the deletion went on through the pause"

        app.click_operation("Cancel the operation", 'Deleting "heap"')
        app.wait_for_operations_done()
        left = len(os.listdir(heap))
        assert 0 < left < 300, f"{left} of the 300 files are left"
        _wait_until(
            lambda: any(text.startswith("Deletion stopped: ") for text in _labels_in_the_list(app)),
            "no toast said how far the deletion got",
        )

        # The folder is there still, but what was in it is gone for good: Ctrl+Z says so, and
        # does not go past it to whatever was done before. Once the list has gone, which it does
        # a moment after the last operation: open, it takes the keys.
        _wait_until(lambda: app.operations_button() is None, "the operations' list never went")
        app.press("z", mods=["ctrl"])
        _wait_until(
            lambda: "It cannot be undone: the files were deleted permanently" in _labels_in_the_list(app),
            "Ctrl+Z went past a deletion stopped halfway",
        )


@NEEDS_KEYBOARD
def test_delete_in_the_path_entry_is_the_entrys(app):
    """Delete and Shift+Delete belong to a text field while one has the keyboard."""
    app.focus_row("alpha.txt")
    shown = app.panel_path()
    app.press("l", mods=["ctrl"])
    app.press("Delete")
    app.press("Delete", mods=["shift"])
    _wait_until(lambda: app.panel_path() != shown, "Delete never reached the path entry")
    assert app.exists("alpha.txt"), "Delete in the path entry deleted a file"
    assert len(app.window_titles()) == 1, "Delete in the path entry asked about deleting"


@NEEDS_KEYBOARD
def test_ctrl_z_in_the_path_entry_is_the_entrys(app):
    _create_folder(app, "fresh")
    app.press("l", mods=["ctrl"])
    app.press("a")
    _undo(app)
    time.sleep(1.5)
    assert app.exists("fresh"), "Ctrl+Z in the path entry undid a file operation"


@NEEDS_KEYBOARD
def test_ctrl_z_works_with_the_history_off():
    with App(files=["beta.txt"], settings={"save-history": "false"}) as app:
        _rename(app, "beta.txt", "beta2.txt")
        _undo(app)
        _wait_until(lambda: app.exists("beta.txt"), "the rename was never undone")


# --- operations in the history window -------------------------------------------


@NEEDS_KEYBOARD
def test_the_history_window_shows_todays_operations(app):
    _create_folder(app, "fresh")
    _rename(app, "beta.txt", "beta2.txt")

    window = _open_history(app)
    _wait_for_labels(
        app, window,
        lambda labels: {
            "Today",
            'Folder "fresh" created',
            '"beta.txt" renamed to "beta2.txt"',
        } <= set(labels),
        "the operations are not in the history",
    )


# A rename from a session before this one: old.txt became new.txt an hour ago.
_EARLIER_RENAME = (
    "(1, [(7, 'rename', {now} - 3600, {now} - 3600, "
    "[(b'{home}/old.txt', b'{home}/new.txt', '{home}/old.txt', '{home}/new.txt', false)], "
    "1, 'completed', '', 0, false)])"
)


def _earlier_rename(app_files):
    """An App whose journal holds a rename from a session before, as GVariant text.

    GVariant's text form has no arithmetic, so the times are worked out here.
    """
    now = int(time.time())
    journal = _EARLIER_RENAME.replace("{now} - 3600", str(now - 3600))
    return App(files=app_files, journal=journal)


def test_an_earlier_operation_is_undone_from_the_history_window():
    """Ctrl+Z is this session's; an operation from before is undone by its button."""
    with _earlier_rename(["new.txt"]) as app:
        window = _open_history(app)
        app.click('Undo: "old.txt" renamed to "new.txt"', root=window, depth=POPOVER_DEPTH)
        app.wait_for_dialog_closed("History")
        _wait_until(lambda: app.exists("old.txt"), "the rename was never undone")
        assert not app.exists("new.txt")


@NEEDS_KEYBOARD
def test_an_operation_in_the_history_window_shows_where_it_left_things():
    with _earlier_rename(["new.txt", "other.txt"]) as app:
        window = _open_history(app)
        app.type_into(app.find("entry", root=window, depth=POPOVER_DEPTH), "old")
        app.press("Return")
        app.wait_for_dialog_closed("History")
        _wait_until(lambda: app.focused_row() == "new.txt", "the cursor is not on the result")


# A copy from a session before this one, in the journal's first version, which noted
# nothing of what a copy was like: copy.txt, made from orig.txt where nothing stood.
_EARLIER_COPY = (
    "(1, [(8, 'copy', {now} - 3600, {now} - 3600, "
    "[(b'{home}/orig.txt', b'{home}/copy.txt', '{home}/orig.txt', '{home}/copy.txt', true)], "
    "1, 'completed', '', 0, false)])"
)


def test_an_earlier_copy_nothing_was_noted_of_is_asked_about():
    """Whether such a copy has been worked on since cannot be told, so undoing it asks."""
    journal = _EARLIER_COPY.replace("{now} - 3600", str(int(time.time()) - 3600))
    with App(files=["orig.txt", "copy.txt"], journal=journal) as app:
        window = _open_history(app)
        app.click('Undo: Copied "orig.txt"', root=window, depth=POPOVER_DEPTH)
        app.wait_for_dialog_closed("History")
        dialog = app.wait_for_dialog("Undo the copy?")
        assert app.find(
            "label",
            "Whether the copies have been changed since they were made is not known: nothing was noted of "
            "them then. They will be moved to the wastebasket.",
            root=dialog,
        ), "the question does not say why it is asked"
        app.click("Move to Wastebasket", root=dialog)
        _wait_until(lambda: not app.exists("copy.txt"), "the copy was never taken away")
        assert app.exists("orig.txt"), "undoing touched the source"


# --- the file list's columns ---------------------------------------------------


def _wait_for_columns(app, titles, side=0):
    for _ in range(40):
        if app.panel_columns(side) == titles:
            return
        time.sleep(0.25)
    raise AssertionError(f"the columns are {app.panel_columns(side)}, not {titles}")


def test_the_file_list_shows_type_size_date_and_permissions():
    """Four columns after the name by default, the ones a two-panel file manager has
    always had; a folder has neither size nor type."""
    long_ago = int(time.mktime((2024, 8, 2, 12, 0, 0, 0, 0, -1)))
    with App(
        files={"notes.pdf": "x" * 2048},
        dirs=["src"],
        mtimes={"notes.pdf": long_ago},
        modes={"notes.pdf": 0o640, "src": 0o750},
    ) as app:
        assert app.panel_columns() == ["Name", "Type", "Size", "Modified", "Permissions"]
        assert app.row_cells("notes.pdf") == [
            "notes.pdf",
            "pdf",
            "2.0\xa0kB",
            "Aug 2 2024",
            "-rw-r-----",
        ]
        _name, kind, size, _today, permissions = app.row_cells("src")
        assert (kind, size, permissions) == ("", "", "drwxr-x---")


def test_the_columns_follow_the_settings_as_they_change():
    """Which columns are shown and in what order is two settings, shared by both panels,
    and a change applies at once — as a switch in the preferences window makes it."""
    import pwd

    with App(files=["a.txt"]) as app:
        app.set_setting("visible-columns", "['size', 'owner']")
        _wait_for_columns(app, ["Name", "Size", "Owner"])
        app.set_setting("column-order", "['owner', 'size']")
        _wait_for_columns(app, ["Name", "Owner", "Size"])
        assert app.panel_columns(1) == ["Name", "Owner", "Size"]
        assert app.row_cells("a.txt")[1] == pwd.getpwuid(os.getuid()).pw_name


# --- sorting --------------------------------------------------------------------

# By name a, b, c; by size b, a, c, largest first.
SIZED = {"a.txt": "22", "b.txt": "333", "c.txt": "1"}


def _wait_for_files(app, names, side=0):
    for _ in range(40):
        if app.panel_files(side) == names:
            return
        time.sleep(0.25)
    raise AssertionError(f"the panel shows {app.panel_files(side)}, not {names}")


@NEEDS_KEYBOARD
def test_ctrl_f6_sorts_by_size_largest_first_and_again_the_other_way():
    """Total Commander's Ctrl+F6 starts with the largest on top, and turns the order
    round when pressed again. ".." and the folders stay above the files either way, and
    the other panel keeps an order of its own."""
    with App(files=SIZED, dirs=["y-dir", "x-dir"]) as app:
        _wait_for_files(app, ["..", "x-dir", "y-dir", "a.txt", "b.txt", "c.txt"])
        app.press("F6", mods=["ctrl"])
        _wait_for_files(app, ["..", "x-dir", "y-dir", "b.txt", "a.txt", "c.txt"])
        assert app.get_setting("sort-left") == "('size', true)"
        app.press("F6", mods=["ctrl"])
        _wait_for_files(app, ["..", "x-dir", "y-dir", "c.txt", "a.txt", "b.txt"])
        assert app.panel_files(1) == ["..", "x-dir", "y-dir", "a.txt", "b.txt", "c.txt"]


@NEEDS_KEYBOARD
def test_ctrl_f5_sorts_by_date_newest_first():
    now = int(time.time())
    with App(
        files=["mid.txt", "new.txt", "old.txt"],
        mtimes={"old.txt": now - 3 * 86400, "mid.txt": now - 86400, "new.txt": now - 60},
    ) as app:
        app.press("F5", mods=["ctrl"])
        _wait_for_files(app, ["..", "new.txt", "mid.txt", "old.txt"])


@NEEDS_KEYBOARD
def test_ctrl_f4_sorts_by_type_and_ctrl_f3_by_name_without_viewing():
    """By type means by what the column shows — pdf, rust, text. And Ctrl+F3 is not F3:
    with the cursor on a text file, it sorts and opens no viewer."""
    with App(files=["a.rs", "b.pdf", "c.txt"]) as app:
        app.press("F4", mods=["ctrl"])
        _wait_for_files(app, ["..", "b.pdf", "a.rs", "c.txt"])
        app.focus_row("c.txt")
        app.press("F3", mods=["ctrl"])
        _wait_for_files(app, ["..", "a.rs", "b.pdf", "c.txt"])
        time.sleep(1)
        assert not any(t.startswith("View") for t in app.window_titles())


def test_names_sort_in_the_order_of_the_language(a_real_locale):
    """An "é" goes with "e", as in a dictionary, and not by its code point after "z"; and a
    capital does not outweigh a number."""
    names = ["zebra", "éclair", "fig", "east", "file10", "File3", "file2"]
    with App(files=names, real_locale=a_real_locale) as app:
        _wait_for_files(app, ["..", "east", "éclair", "fig", "file2", "File3", "file10", "zebra"])


def test_each_panel_starts_in_the_order_it_was_left_in():
    with App(files=SIZED, settings={"sort-right": "('size', true)"}) as app:
        assert app.panel_files(0) == ["..", "a.txt", "b.txt", "c.txt"]
        assert app.panel_files(1) == ["..", "b.txt", "a.txt", "c.txt"]


# --- the preferences page of the file list ---------------------------------------


def _open_list_preferences(app):
    """The preferences window, on its "File List" page.

    The window opens through its action — menu items have no accessible name — and the
    page by its tab's ``click``, which GTK 4.22 has. In 4.14 a tab in a view switcher had
    no action over AT-SPI, but took the focus with Tab, and Space picked it; with 4.22 Tab
    reaches only the tab showing, the others being a step of the arrows. A page that is not
    showing has no widgets in the tree at all.
    """
    import gi
    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi

    app.activate_action("preferences")
    window = app.wait_for_dialog("Preferences")
    tab = app.find("page tab", "File List", root=window, depth=30)
    if has_action(tab):
        tab.do_action(0)
    else:
        for _ in range(12):
            if tab.get_state_set().contains(Atspi.StateType.FOCUSED):
                break
            app.press("Tab")
        else:
            raise AssertionError("the page's tab never took the focus")
        app.press("space")
    app.find("check box", "Owner", root=window, depth=40)
    return window


@NEEDS_KEYBOARD
def test_a_switch_in_the_preferences_shows_a_column_in_both_panels():
    """A switch row's check box is named after the row: the column's title."""
    with App(files=["a.txt"]) as app:
        window = _open_list_preferences(app)
        app.find("check box", "Owner", root=window, depth=40).do_action(0)
        _wait_for_columns(app, ["Name", "Type", "Size", "Modified", "Permissions", "Owner"])
        _wait_for_columns(app, ["Name", "Type", "Size", "Modified", "Permissions", "Owner"], side=1)
        assert app.get_setting("visible-columns") == (
            "['type', 'size', 'modified', 'permissions', 'owner']"
        )


@NEEDS_KEYBOARD
def test_a_column_is_moved_from_its_menu_and_put_back_by_the_defaults():
    """The "⋮" is a box of flat buttons, and its button is named after its column — so a
    test can reach it, and so can a screen reader."""
    with App(files=["a.txt"]) as app:
        window = _open_list_preferences(app)
        menu = app.find("toggle button", 'Move the column "Permissions"', root=window, depth=40)
        # With GTK 4.22, activating a button below the fold scrolls the page to it, and
        # the popover opened meanwhile closes again: on screen and in the tree, nothing.
        # Brought into view by the keyboard first, it opens at the first click.
        app.tab_to(menu)
        menu.do_action(0)
        app.click("Move to Top", root=app.app_root(), depth=40)
        _wait_for_columns(app, ["Name", "Permissions", "Type", "Size", "Modified"])
        app.click("Restore Defaults", root=window, depth=40)
        _wait_for_columns(app, ["Name", "Type", "Size", "Modified", "Permissions"])


@NEEDS_KEYBOARD
def test_numeric_permissions_are_switched_on_in_the_preferences():
    with App(files=["a.txt"], modes={"a.txt": 0o640}) as app:
        assert app.row_cells("a.txt")[4] == "-rw-r-----"
        window = _open_list_preferences(app)
        app.find("check box", "Numeric permissions", root=window, depth=40).do_action(0)
        for _ in range(40):
            if app.row_cells("a.txt")[4] == "640":
                break
            time.sleep(0.25)
        else:
            raise AssertionError(f"the permissions still read {app.row_cells('a.txt')[4]!r}")


@NEEDS_KEYBOARD
def test_sizes_are_counted_by_1000_or_by_1024_as_the_preferences_say():
    """By 1000 as GNOME counts, with the language's decimal comma, and in the properties to
    the byte as well; by 1024 with the switch. The units are GLib's, from its catalogue."""
    with App(files={"a.bin": "x" * 1536}) as app:
        assert app.row_cells("a.bin")[2] == "1.5\xa0kB"
        app.focus_row("a.bin")
        app.press("Return", mods=["alt"])
        title = 'Properties of "a.bin"'
        assert _property(app, title, "Size") == "1.5\xa0kB (1536 bytes)"
        app.press("Escape")
        app.wait_for_dialog_closed(title)
        window = _open_list_preferences(app)
        switch = app.find("check box", "Sizes in binary units", root=window, depth=40)
        switch.do_action(0)
        _wait_until(lambda: app.row_cells("a.bin")[2] == "1.5\xa0KiB", "the size kept its units")


@NEEDS_KEYBOARD
def test_full_dates_are_switched_on_in_the_preferences():
    long_ago = int(time.mktime((2024, 8, 2, 12, 0, 0, 0, 0, -1)))
    with App(files=["a.txt"], mtimes={"a.txt": long_ago}) as app:
        assert app.row_cells("a.txt")[3] == "Aug 2 2024"
        window = _open_list_preferences(app)
        app.find("check box", "Full dates", root=window, depth=40).do_action(0)
        for _ in range(40):
            if app.row_cells("a.txt")[3] == "2024-08-02 12:00":
                break
            time.sleep(0.25)
        else:
            raise AssertionError(f"the date still reads {app.row_cells('a.txt')[3]!r}")


def test_a_file_whose_name_says_nothing_is_typed_by_what_it_holds():
    """No type claims `.cfg`, so the file is opened, once the listing is on screen, and
    found to be text. An empty file has nothing to tell by and stays without a type."""
    with App(files={"aruba.cfg": "hostname core-1\nvlan 10\n", "notes": ""}) as app:
        for _ in range(40):
            if app.row_cells("aruba.cfg")[1] == "text":
                break
            time.sleep(0.25)
        else:
            raise AssertionError(f"aruba.cfg is typed {app.row_cells('aruba.cfg')[1]!r}")
        assert app.row_cells("notes")[1] == ""


# --- the context menu -------------------------------------------------------------

# Whether gvfs's admin backend is here: the lock buttons, and the menus' items for the
# administrator, are only where it is.
ADMIN_INSTALLED = any(
    os.path.exists(os.path.join(d, "gvfsd-admin")) for d in ("/usr/libexec", "/usr/lib/gvfs")
)

# What the menu of one file offers, in order. The keys beside the items are not part of
# their text.
FILE_MENU = [
    "Open",
    "Open with",
    "View",
    "Edit",
    *(["Edit as the administrator"] if ADMIN_INSTALLED else []),
    "Copy to the other panel…",
    "Move to the other panel…",
    "Make a symbolic link…",
    "Make a hard link…",
    "Rename…",
    "Delete",
    "Copy the path",
    "Checksum…",
    "Properties",
]
FOLDER_MENU = [
    "New folder…",
    "Open a terminal here",
    "Copy the path",
    "Show hidden files",
    "Mark by Pattern…",
    "Unmark by Pattern…",
    "Invert Marks",
    "Properties",
]

# An application of the test's own, which opens text and writes down what it was given.
FAKE_VIEWER = {"fake": {"name": "Fake Viewer", "types": ["text/plain"], "default": True}}


def _open_menu_on(app, name):
    app.focus_row(name)
    return app.open_context_menu()


@NEEDS_KEYBOARD
def test_the_menu_key_and_shift_f10_open_the_menu_of_the_file_under_the_cursor(app):
    """With nothing marked the menu is about the row under the cursor, as F5 would be: a
    menu shown over one row must not act on another."""
    assert [item.text for item in _open_menu_on(app, "alpha.txt")] == FILE_MENU
    app.press("Escape")
    app.wait_for_menu_closed()
    assert [item.text for item in app.open_context_menu("F10", mods=["shift"])] == FILE_MENU
    app.press("Escape")
    # The menu's item copies the row under the cursor, as F5 does.
    app.press("Tab")
    app.focus_row("subdir")
    app.press("Return")
    _wait_until(lambda: app.panel_path(1).endswith("/subdir"), "the right panel never moved")
    app.press("Tab")
    app.focus_row("alpha.txt")
    app.open_context_menu()
    app.click_menu_item("Copy to the other panel…")
    app.click("Cancel", root=app.wait_for_dialog("Copy files"))


@NEEDS_KEYBOARD
def test_a_folders_menu_opens_it_in_the_other_panel_and_does_not_view_it(app):
    texts = [item.text for item in _open_menu_on(app, "subdir")]
    assert "Open in the other panel" in texts
    assert "Open in a terminal" in texts
    assert "View" not in texts and "Edit" not in texts
    app.click_menu_item("Open in the other panel")
    _wait_until(lambda: app.panel_path(1).endswith("/subdir"), "the right panel never moved")
    assert not app.panel_path(0).endswith("/subdir")


@NEEDS_KEYBOARD
def test_with_nothing_selected_the_menu_is_the_folders_and_shows_hidden_files(app):
    """On ".." the menu is about the folder the panel stands in; its hidden-files item is a
    check item that follows the setting."""
    app.press("Home")
    items = app.open_context_menu()
    assert [item.text for item in items] == FOLDER_MENU
    assert not items[3].checked
    assert ".hidden" not in app.panel_files()
    app.click_menu_item("Show hidden files")
    app.wait_for_file_in_panel(".hidden")
    assert app.get_setting("show-hidden-files") == "true"
    app.press("Home")
    assert app.open_context_menu()[3].checked


@NEEDS_KEYBOARD
def test_the_menus_items_are_wired(app):
    """As with the toolbar, every item is pressed for real: an action that names the wrong
    handler, or none, would only show when someone used it."""
    _right_panel_into_subdir(app)
    for item, title in [
        ("Rename…", "Rename the file"),
        ("Copy to the other panel…", "Copy files"),
    ]:
        _open_menu_on(app, "gamma.log")
        app.click_menu_item(item)
        app.click("Cancel", root=app.wait_for_dialog(title))
        app.wait_for_dialog_closed(title)

    app.press("Home")
    app.open_context_menu()
    app.click_menu_item("New folder…")
    app.click("Cancel", root=app.wait_for_dialog("Create a new folder"))
    app.wait_for_dialog_closed("Create a new folder")

    _open_menu_on(app, "gamma.log")
    app.click_menu_item("Delete")
    app.click("Cancel", root=app.app_root())
    time.sleep(1)
    assert app.exists("gamma.log"), "the deletion was cancelled — the file must survive"

    _open_menu_on(app, "gamma.log")
    app.click_menu_item("Move to the other panel…")
    _confirm_move(app)
    _wait_until(lambda: app.exists("subdir", "gamma.log"), "the file was never moved")


# --- links ------------------------------------------------------------------------

SYMLINK_ITEM = "Make a symbolic link…"
HARD_LINK_ITEM = "Make a hard link…"
SYMLINK_TITLE = "Make a symbolic link"
HARD_LINK_TITLE = "Make a hard link"


def _link_dialog(app, name, item, title):
    """The menu on `name`, its link item, and the dialog that opens."""
    _open_menu_on(app, name)
    app.click_menu_item(item)
    return app.wait_for_dialog(title)


def _create_button(app, dialog):
    return app.find("push button", "Create", root=dialog)


@NEEDS_KEYBOARD
def test_a_symbolic_link_goes_into_the_other_panel_holding_the_files_path(app):
    """The dialog opens on the other panel's folder, and the line under the path says what
    the link will hold; made, the link holds just that."""
    _right_panel_into_subdir(app)
    dialog = _link_dialog(app, "gamma.log", SYMLINK_ITEM, SYMLINK_TITLE)
    assert app.find("label", 'Where to make a symbolic link to the file "gamma.log":', root=dialog)
    _verdict_says(app, dialog, f"Path in the link: {app.path('gamma.log')}")
    app.click("Create", root=dialog)
    app.wait_for_dialog_closed(SYMLINK_TITLE)
    _wait_until(lambda: app.lexists("subdir", "gamma.log"), "no link was made")
    assert os.readlink(app.path("subdir", "gamma.log")) == app.path("gamma.log")
    _wait_until(lambda: "gamma.log" in app.panel_files(1), f"the other panel has {app.panel_files(1)}")


@NEEDS_KEYBOARD
def test_a_relative_path_is_shown_before_the_link_is_made_and_kept_for_next_time(app):
    _right_panel_into_subdir(app)
    dialog = _link_dialog(app, "gamma.log", SYMLINK_ITEM, SYMLINK_TITLE)
    assert not _checked(_option(app, dialog, "Relative path"))
    _flip_option(app, dialog, "Relative path")
    _verdict_says(app, dialog, "Path in the link: ../gamma.log")
    _wait_until(lambda: app.get_setting("link-relative") == "true", "the switch was not kept")
    app.click("Create", root=dialog)
    app.wait_for_dialog_closed(SYMLINK_TITLE)
    _wait_until(lambda: app.lexists("subdir", "gamma.log"), "no link was made")
    assert os.readlink(app.path("subdir", "gamma.log")) == "../gamma.log"

    app.press("Home")
    dialog = _link_dialog(app, "alpha.txt", SYMLINK_ITEM, SYMLINK_TITLE)
    _verdict_says(app, dialog, "Path in the link: ../alpha.txt")
    assert _checked(_option(app, dialog, "Relative path"))
    app.click("Cancel", root=dialog)


@NEEDS_KEYBOARD
def test_a_hard_link_is_the_same_file_and_ctrl_z_takes_it_away(app):
    _right_panel_into_subdir(app)
    dialog = _link_dialog(app, "gamma.log", HARD_LINK_ITEM, HARD_LINK_TITLE)
    assert app.find("label", 'Where to make a hard link to the file "gamma.log":', root=dialog)
    assert _options(app, dialog) == [], "a hard link has no options"
    app.click("Create", root=dialog)
    app.wait_for_dialog_closed(HARD_LINK_TITLE)
    _wait_until(lambda: app.exists("subdir", "gamma.log"), "no link was made")
    # The entries themselves: a symbolic link in its place would lead to the same file.
    made, first = (os.lstat(app.path(*at)) for at in (("subdir", "gamma.log"), ("gamma.log",)))
    assert stat.S_ISREG(made.st_mode)
    assert (made.st_dev, made.st_ino, made.st_nlink) == (first.st_dev, first.st_ino, 2)

    _undo(app)
    _wait_until(lambda: not app.lexists("subdir", "gamma.log"), "Ctrl+Z left the link")
    assert app.exists("gamma.log")
    assert app.find("label", "1 link removed")


@NEEDS_KEYBOARD
def test_links_are_made_as_an_operation_and_stopped_halfway_are_taken_away():
    """Sixty links in the operations' list: counted, and stopped there. The ones made stay, and
    Ctrl+Z takes away just those — of the links, it says, not of the files they lead to."""
    files = [*(f"heap/{name}" for name in SIXTY), "subdir/inside.txt"]
    with App(files=files, entry_pace=2) as app:
        _right_panel_into_subdir(app)
        app.enter("heap")
        app.wait_for_file_in_panel(SIXTY[0])
        app.focus_row(SIXTY[0])
        app.press("a", mods=["ctrl"])
        app.open_context_menu()
        app.click_menu_item(SYMLINK_ITEM)
        dialog = app.wait_for_dialog(SYMLINK_TITLE)
        button = _create_button(app, dialog)
        _wait_until(lambda: _sensitive(button), "the links were never let through")
        app.click("Create", root=dialog)

        def made():
            return sorted(name for name in os.listdir(app.path("subdir")) if name != "inside.txt")

        buttons = app.open_operations()
        title = "Making 60 links"
        assert f"Cancel the operation: {title}" in buttons, buttons
        _counted(app, "Made ")
        # Eight, for the undoing of them to last until the list is looked at.
        _wait_until(lambda: len(made()) >= 8, "the links are not being made")
        app.click_operation("Cancel the operation", title)
        app.wait_for_operations_done()
        links = made()
        assert 8 <= len(links) < 60, f"{len(links)} links were made"
        assert all(os.path.islink(app.path("subdir", name)) for name in links)
        said = f"Making the links stopped: {len(links)} of 60 made"
        _wait_until(lambda: said in _labels_in_the_list(app), "no toast said how far it got")

        _wait_until(lambda: app.operations_button() is None, "the operations' list never went")
        app.press("z", mods=["ctrl"])
        buttons = app.open_operations()
        assert any(name.startswith("Cancel the operation: Deleting ") and name.endswith((" links", " link"))
                   for name in buttons), buttons
        _wait_until(lambda: made() == [], "not all the links were taken away", timeout=60)
        assert sorted(os.listdir(app.path("heap"))) == SIXTY


@NEEDS_KEYBOARD
def test_a_name_taken_or_another_disk_refuses_the_link(app):
    """A link replaces nothing: a name taken greys the button until another is typed. And a
    hard link stays on its file's disk — /dev/shm is a filesystem of its own."""
    with open(app.path("subdir", "gamma.log"), "w") as handle:
        handle.write("already there")
    _right_panel_into_subdir(app)
    dialog = _link_dialog(app, "gamma.log", SYMLINK_ITEM, SYMLINK_TITLE)
    _verdict_says(app, dialog, '"gamma.log" is already in this folder')
    assert not _sensitive(_create_button(app, dialog))
    app.type_into(_destination_field(app, dialog), "gamma-link.log")
    _verdict_says(app, dialog, f'Under the name "gamma-link.log"\nPath in the link: {app.path("gamma.log")}')
    _wait_until(lambda: _sensitive(_create_button(app, dialog)), "still greyed")
    app.click("Cancel", root=dialog)
    app.wait_for_dialog_closed(SYMLINK_TITLE)
    assert open(app.path("subdir", "gamma.log")).read() == "already there"

    dialog = _link_dialog(app, "gamma.log", HARD_LINK_ITEM, HARD_LINK_TITLE)
    app.type_into(_destination_field(app, dialog), "/dev/shm")
    _verdict_says(app, dialog, "A hard link can only be made on the same disk as the file")
    assert not _sensitive(_create_button(app, dialog))
    app.click("Cancel", root=dialog)


@NEEDS_KEYBOARD
def test_a_folder_gets_a_symbolic_link_beside_it_and_no_hard_one(app):
    """Both panels in one folder: refused as it stands, as F5 is, and made under a new name."""
    texts = [item.text for item in _open_menu_on(app, "subdir")]
    assert SYMLINK_ITEM in texts and HARD_LINK_ITEM not in texts
    app.click_menu_item(SYMLINK_ITEM)
    dialog = app.wait_for_dialog(SYMLINK_TITLE)
    assert app.find("label", 'Where to make a symbolic link to the folder "subdir":', root=dialog)
    _verdict_says(app, dialog, "The source and the target are the same folder")
    app.type_into(_destination_field(app, dialog), "subdir-link")
    _verdict_says(app, dialog, f'Under the name "subdir-link"\nPath in the link: {app.path("subdir")}')
    app.click("Create", root=dialog)
    _wait_until(lambda: app.lexists("subdir-link"), "no link was made")
    assert os.readlink(app.path("subdir-link")) == app.path("subdir")


@NEEDS_KEYBOARD
def test_an_application_started_from_here_is_handed_an_activation_token():
    """Enter and F4 start the application with the display's launch context, which hands
    it an activation token: on Wayland a window that comes without one may open behind
    ours. Both used to launch with no context, and no token came."""
    with App(files=["a.txt"], apps=FAKE_VIEWER) as app:
        app.focus_row("a.txt")
        app.press("Return")
        assert app.wait_for_opened("fake") == [app.path("a.txt")]
        app.press("F4")
        _wait_until(lambda: len(app.wait_for_opened("fake")) == 2, "F4 started nothing")
        tokens = app.activation_tokens("fake")
        assert len(tokens) == 2 and all(tokens), f"the application was handed {tokens}"


@NEEDS_KEYBOARD
def test_open_and_open_with_hand_the_file_to_an_application():
    with App(files=["a.txt"], apps=FAKE_VIEWER) as app:
        _open_menu_on(app, "a.txt")
        app.click_menu_item("Open")
        assert app.wait_for_opened("fake") == [app.path("a.txt")]

        _open_menu_on(app, "a.txt")
        app.click_menu_item("Open with")
        _wait_until(lambda: "Fake Viewer" in app.menu_texts(), "the submenu never opened")
        assert "Other application…" in app.menu_texts()
        app.click_menu_item("Fake Viewer")
        _wait_until(
            lambda: app.wait_for_opened("fake") == [app.path("a.txt")] * 2,
            "Fake Viewer was not handed the file a second time",
        )


@NEEDS_KEYBOARD
def test_open_asks_before_it_opens_many_files():
    """Five open at once; six ask first, and open once told to — the item picked by a slip with
    three hundred pictures marked opened three hundred windows."""
    names = [f"{number}.txt" for number in range(1, 7)]
    with App(files=names, apps=FAKE_VIEWER) as app:
        app.focus_row("1.txt")
        app.press("a", mods=["ctrl"])
        app.open_context_menu()
        app.click_menu_item("Open")
        app.wait_for_dialog("Open 6 files?")
        app.press("Escape")
        app.wait_for_dialog_closed("Open 6 files?")
        time.sleep(1)
        assert not os.path.exists(app.opened("fake")), "Escape opened them"

        app.open_context_menu()
        app.click_menu_item("Open")
        app.click("Open", root=app.wait_for_dialog("Open 6 files?"))
        every = [app.path(name) for name in names]
        _wait_until(lambda: sorted(app.wait_for_opened("fake")) == every, "not all of the six were opened")

        app.focus_row("6.txt")
        app.mark_current_row()
        app.open_context_menu()
        app.click_menu_item("Open")
        _wait_until(lambda: sorted(app.wait_for_opened("fake")) == sorted(every + every[:5]), "the five were not opened")
        assert app.window_titles() == [""], f"five were asked about: {app.window_titles()}"


@NEEDS_KEYBOARD
def test_copying_the_path_puts_it_on_the_clipboard(app):
    """Ctrl+Shift+C, or the item, and the path is what Ctrl+V gives in the path entry: of
    the row under the cursor, nothing being marked. With the cursor on ".." it is the
    folder's own."""
    app.focus_row("gamma.log")
    app.press("c", mods=["ctrl", "shift"])
    app.press("l", mods=["ctrl"])
    app.press("v", mods=["ctrl"])
    _wait_until(lambda: app.panel_path() == app.path("gamma.log"), "the path was not copied")
    app.press("Escape")

    app.press("Home")
    app.open_context_menu()
    app.click_menu_item("Copy the path")
    app.wait_for_menu_closed()
    app.press("l", mods=["ctrl"])
    app.press("v", mods=["ctrl"])
    _wait_until(lambda: app.panel_path() == app.home, "the folder's path was not copied")


@NEEDS_KEYBOARD
@NEEDS_ARCHIVES
def test_inside_an_archive_the_items_that_write_are_greyed_out(app_with_archive):
    """Offered, so it is plain that they exist, and greyed out, since an archive is opened
    read-only; copying out of it is still possible."""
    app = app_with_archive
    _enter_the_archive(app)
    sensitive = {item.text: item.sensitive for item in _open_menu_on(app, "top.txt")}
    assert not sensitive["Rename…"]
    assert not sensitive["Delete"]
    assert not sensitive["Move to the other panel…"]
    assert sensitive["Copy to the other panel…"]


def _fake_terminal(tmp_path):
    """A terminal of the test's own: it writes down the folder it was started in, and
    beside it the activation token it was handed."""
    script = tmp_path / "fake-terminal"
    ran_in = tmp_path / "ran-in"
    tokens = tmp_path / "tokens"
    script.write_text(
        "#!/bin/sh\n"
        f'pwd >> "{ran_in}"\n'
        f'printf "%s\\n" "${{XDG_ACTIVATION_TOKEN:-$DESKTOP_STARTUP_ID}}" >> "{tokens}"\n'
    )
    script.chmod(0o755)
    return script, ran_in


@NEEDS_KEYBOARD
def test_f9_and_the_menu_open_a_terminal_in_the_folder(tmp_path):
    """F9 is the folder the panel stands in, as in Double Commander; the menu of a folder
    opens one in that folder. The folder is the terminal's working directory and nothing
    is passed to it — which is what lets any command line work."""
    script, ran_in = _fake_terminal(tmp_path)
    with App(dirs=["sub"], settings={"terminal": f"'{script}'"}) as app:
        app.press("F9")
        _wait_until(ran_in.exists, "the terminal never ran")
        _open_menu_on(app, "sub")
        app.click_menu_item("Open in a terminal")
        _wait_until(
            lambda: ran_in.read_text().splitlines() == [app.home, app.path("sub")],
            f"the terminal ran in {ran_in.read_text().splitlines()}",
        )
        # With an activation token, so that on Wayland it comes up in front: started by its
        # name, it used to be given the environment of this process and no token.
        if tokens_without_a_desktop_file():
            tokens = (tmp_path / "tokens").read_text().splitlines()
            assert len(tokens) == 2 and all(tokens), f"the terminal was handed {tokens}"


@NEEDS_KEYBOARD
def test_a_terminal_that_cannot_start_is_reported():
    """A toast says so, with GLib's own reason after the colon."""
    with App(settings={"terminal": "'/nonexistent/terminal'"}) as app:
        app.press("F9")
        _wait_until(
            lambda: any(
                label.get_name().startswith("Could not start the terminal: ")
                for label in app.find_all("label")
            ),
            "no toast said the terminal would not start",
        )


# --- the properties window ----------------------------------------------------------


def _property(app, window_title, title):
    """The value of a row of the properties window: the label after its title."""
    window = app.wait_for_dialog(window_title)
    for _ in range(40):
        labels = app.secondary_window_labels(depth=40)
        if title in labels:
            return labels[labels.index(title) + 1]
        time.sleep(0.25)
    raise AssertionError(f"no row {title!r} in {window.get_name()!r}: {labels}")


@NEEDS_KEYBOARD
def test_alt_enter_shows_the_properties_of_a_file():
    with App(files={"a.txt": "hello"}, modes={"a.txt": 0o640}) as app:
        app.focus_row("a.txt")
        app.press("Return", mods=["alt"])
        title = 'Properties of "a.txt"'
        assert _property(app, title, "Size") == "5 bytes"
        assert _property(app, title, "Type").endswith("(text/plain)")
        # The permissions are the editor's, which shows them as a number too.
        import gi
        gi.require_version("Atspi", "2.0")
        from gi.repository import Atspi

        window = app.wait_for_dialog(title)
        number = app.find("text", root=app.find("list item", "As a number As a number", root=window, depth=40))
        _wait_until(lambda: Atspi.Text.get_text(number, 0, -1) == "640", "the number is not 640")
        assert _property(app, title, "Location") == app.home
        app.press("Escape")
        app.wait_for_dialog_closed(title)


@NEEDS_KEYBOARD
def test_a_folders_properties_count_what_is_in_it():
    """Two files and a folder inside, the folder holding a third: four items, counted in
    the background while the window is up."""
    with App(files={"box/a": "12", "box/b": "345", "box/inner/c": "6"}) as app:
        _open_menu_on(app, "box")
        app.click_menu_item("Properties")
        title = 'Properties of "box"'
        _wait_until(
            lambda: _property(app, title, "Contents") == "4 items, 6 bytes",
            f"the count reads {_property(app, title, "Contents")!r}",
        )


@NEEDS_KEYBOARD
def test_with_nothing_selected_the_properties_are_the_folders():
    """In a folder of its own: the home holds the settings, hidden, and they count too."""
    with App(files={"box/a.txt": "12345"}) as app:
        app.focus_row("box")
        app.press("Return")
        app.wait_for_file_in_panel("a.txt")
        app.press("Home")
        app.open_context_menu()
        app.click_menu_item("Properties")
        title = 'Properties of "box"'
        _wait_until(
            lambda: _property(app, title, "Contents") == "1 item, 5 bytes",
            "the folder's own contents were not counted",
        )


# --- changing permissions in the properties window ----------------------------------


def _mode(app, *parts):
    return os.stat(app.path(*parts)).st_mode & 0o7777


def _permission_box(app, window, row, label):
    """A check box of the permission grid: in the row for a class, by what it allows."""
    return app.find("check box", label, root=app.find("list item", row, root=window, depth=40), depth=6)


@NEEDS_KEYBOARD
def test_the_properties_change_permissions_by_box_and_by_number():
    """A check box is a chmod there and then, and the panel's column follows; so is a
    number typed in and Enter. The boxes are reached by Tab and ticked by Space: a
    GtkCheckButton offers no action over AT-SPI in GTK 4.14."""
    with App(files=["a.txt"], modes={"a.txt": 0o640}) as app:
        app.focus_row("a.txt")
        app.press("Return", mods=["alt"])
        window = app.wait_for_dialog('Properties of "a.txt"')

        app.tab_to(_permission_box(app, window, "For the group", "Write"))
        app.press("space")
        _wait_until(lambda: _mode(app, "a.txt") == 0o660, f"the mode is {oct(_mode(app, 'a.txt'))}")
        _wait_until(lambda: app.row_cells("a.txt")[4] == "-rw-rw----", "the panel did not follow")

        number = app.find("text", root=app.find("list item", "As a number As a number", root=window, depth=40))
        app.tab_to(number)
        app.press("BackSpace", times=3)
        for digit in "600":
            app.press(digit)
        app.press("Return")
        _wait_until(lambda: _mode(app, "a.txt") == 0o600, f"the mode is {oct(_mode(app, 'a.txt'))}")


@NEEDS_KEYBOARD
def test_a_bit_two_files_differ_in_is_half_set_and_one_click_evens_it_out():
    import gi
    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi

    with App(files=["a.txt", "b.txt"], modes={"a.txt": 0o640, "b.txt": 0o660}) as app:
        app.focus_row("a.txt")
        app.mark_current_row()
        app.mark_current_row()
        app.press("Return", mods=["alt"])
        window = app.wait_for_dialog("Properties of 2 items")
        assert _property(app, "Properties of 2 items", "Location") == app.home
        box = _permission_box(app, window, "For the group", "Write")
        _wait_until(
            lambda: box.get_state_set().contains(Atspi.StateType.INDETERMINATE),
            "the box is not half-set",
        )
        app.tab_to(box)
        app.press("space")
        _wait_until(
            lambda: (_mode(app, "a.txt"), _mode(app, "b.txt")) == (0o660, 0o660),
            f"the modes are {oct(_mode(app, 'a.txt'))} and {oct(_mode(app, 'b.txt'))}",
        )


def _contents_box(app, dialog, group, row, label):
    """A box of the contents dialog: in the group of the folders or the files, in the row
    for a class, by what it allows. The two grids have rows of the same names, the
    folders' first."""
    rows = [node for node in app.find_all("list item", root=dialog, depth=40) if node.get_name() == row]
    assert len(rows) == 2, f"rows named {row!r}: {len(rows)}"
    kind = ["Folders inside", "Files inside"].index(group)
    return app.find("check box", label, root=rows[kind], depth=6)


@NEEDS_KEYBOARD
def test_a_folders_contents_change_only_in_the_boxes_set_or_cleared():
    """Every box starts with a dash, which leaves each one as it was — a program inside
    keeps its running, which one mode for every file took away — and "Apply" does
    nothing until a box is set or cleared. A box goes round: set, cleared, the dash again.
    The folder itself keeps its own."""
    with App(
        files=["box/f", "box/run.sh", "box/inner/g"],
        modes={"box": 0o750, "box/inner": 0o700, "box/f": 0o600, "box/run.sh": 0o700, "box/inner/g": 0o600},
    ) as app:
        _open_menu_on(app, "box")
        app.click_menu_item("Properties")
        window = app.wait_for_dialog('Properties of "box"')
        app.click("To the contents…", root=window, depth=40)
        dialog = app.wait_for_dialog('Permissions of the contents of "box"')
        apply = app.find("push button", "Apply", root=dialog, depth=20)
        assert not _sensitive(apply), "there is something to apply before a box is touched"

        for group, label in [("Folders inside", "Read"), ("Folders inside", "Enter"), ("Files inside", "Read")]:
            box = _contents_box(app, dialog, group, "For the group", label)
            assert _has_state(box, "INDETERMINATE"), f"{group}: {label} does not start with its dash"
            app.tab_to(box)
            app.press("space")
            _wait_until(lambda: _has_state(box, "CHECKED"), f"{group}: {label} was not set")

        round_trip = _contents_box(app, dialog, "Files inside", "For others", "Write")
        app.tab_to(round_trip)
        app.press("space")
        _wait_until(lambda: _has_state(round_trip, "CHECKED"), "the first press did not set the box")
        app.press("space")
        _wait_until(
            lambda: not _has_state(round_trip, "CHECKED") and not _has_state(round_trip, "INDETERMINATE"),
            "the second press did not clear the box",
        )
        app.press("space")
        _wait_until(lambda: _has_state(round_trip, "INDETERMINATE"), "the third press did not bring the dash back")

        assert _sensitive(apply)
        app.click("Apply", root=dialog, depth=20)
        _wait_until(
            lambda: "Changed: 4. Failed: 0." in app.secondary_window_labels(depth=40),
            f"the dialog says {app.secondary_window_labels(depth=40)}",
        )
        assert _mode(app, "box") == 0o750
        assert _mode(app, "box", "inner") == 0o750
        assert _mode(app, "box", "f") == 0o640
        assert _mode(app, "box", "run.sh") == 0o740, "the program lost its running"
        assert _mode(app, "box", "inner", "g") == 0o640
        app.press("Escape")
        app.wait_for_dialog_closed('Permissions of the contents of "box"')
        assert 'Properties of "box"' in app.window_titles(), "Escape closed the properties behind it too"


# --- checksums ----------------------------------------------------------------------

# The digests of "abc": RFC 1321's and FIPS 180's own test vectors.
MD5_ABC = "900150983cd24fb0d6963f7d28e17f72"
SHA256_ABC = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"


def _open_checksums(app, title, name=None):
    """Opens the checksum window from the menu — of the row `name`, or of the marks — and
    returns it."""
    if name is None:
        app.open_context_menu()
    else:
        _open_menu_on(app, name)
    app.click_menu_item("Checksum…")
    return app.wait_for_dialog(title)


def _wait_for_text(app, text, what):
    """Waits for a piece of text in a window other than the main one: a digest, a state."""
    _wait_until(
        lambda: text in app.secondary_window_labels(depth=DIALOG_DEPTH),
        f"{what}: {app.secondary_window_labels(depth=DIALOG_DEPTH)}",
    )


@NEEDS_KEYBOARD
def test_the_checksum_of_a_file_is_shown_in_the_algorithm_chosen_last():
    """SHA-256 at first; MD5 once its toggle is pressed, which the next window starts in."""
    with App(files={"abc.txt": "abc"}) as app:
        title = 'Checksum of "abc.txt"'
        window = _open_checksums(app, title, "abc.txt")
        _wait_for_text(app, SHA256_ABC, "no SHA-256")
        app.find("toggle button", "MD5", root=window, depth=DIALOG_DEPTH).do_action(0)
        _wait_for_text(app, MD5_ABC, "no MD5")
        assert app.get_setting("checksum-algorithm") == "'md5'"
        app.press("Escape")
        app.wait_for_dialog_closed(title)

        _open_checksums(app, title, "abc.txt")
        _wait_for_text(app, MD5_ABC, "the MD5 was not remembered")


@NEEDS_KEYBOARD
def test_the_checksums_of_the_marks_say_what_could_not_be_read():
    """A file, a link that leads nowhere and a FIFO, marked: the file has its digest, and
    the other two say why they have none — the FIFO without holding the reading for ever,
    which a plain open of it would."""
    with App(files={"abc.txt": "abc"}, links={"broken.link": "/nowhere"}) as app:
        os.mkfifo(app.path("pipe"))
        app.wait_for_file_in_panel("pipe")
        app.focus_row("abc.txt")
        for _ in range(3):
            app.mark_current_row()
        assert app.marked_rows() == ["abc.txt", "broken.link", "pipe"]
        _open_checksums(app, "Checksums of 3 files")
        _wait_for_text(app, SHA256_ABC, "no digest of the file")
        _wait_for_text(app, "A link that leads nowhere", "the link said nothing")
        _wait_for_text(app, "Not a regular file", "the FIFO said nothing")



def _pressed_algorithm(app, window):
    """The algorithm whose toggle is down: PRESSED, as a plain toggle button reports it."""
    import gi
    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi

    toggles = app.find_all("toggle button", root=window, depth=DIALOG_DEPTH)
    return [t.get_name() for t in toggles if t.get_state_set().contains(Atspi.StateType.PRESSED)]


@NEEDS_KEYBOARD
def test_a_checksum_copied_by_its_button_matches_when_pasted_to_compare():
    """The copy button puts the digest on the clipboard, Ctrl+V in the field below puts it
    back, and the window says the two are one."""
    with App(files={"abc.txt": "abc"}) as app:
        window = _open_checksums(app, 'Checksum of "abc.txt"', "abc.txt")
        _wait_for_text(app, SHA256_ABC, "no SHA-256")
        copy = app.find("push button", 'Copy the checksum of "abc.txt"', root=window, depth=DIALOG_DEPTH)
        assert copy.do_action(0)
        # The click is carried out a moment after AT-SPI answers; pasted before that, the
        # clipboard held nothing yet.
        _wait_for_text(app, "The checksum is copied", "no word that it was copied")
        app.tab_to(app.find("text", "Compare with", root=window, depth=DIALOG_DEPTH))
        app.press("v", mods=["ctrl"])
        _wait_for_text(app, "The checksums match", "the pasted digest did not match")


@NEEDS_KEYBOARD
def test_a_digest_pasted_to_compare_picks_its_algorithm():
    """An MD5 pasted while the window reads SHA-256 switches it to MD5, toggle and all, and
    is remembered; a digest that is not the file's, or text that is no digest, says so."""
    with App(files={"abc.txt": "abc"}) as app:
        window = _open_checksums(app, 'Checksum of "abc.txt"', "abc.txt")
        field = app.find("text", "Compare with", root=window, depth=DIALOG_DEPTH)
        app.type_into(field, f"{MD5_ABC.upper()}  abc.txt")
        _wait_for_text(app, "The checksums match", "the MD5 did not match")
        assert _pressed_algorithm(app, window) == ["MD5"]
        assert app.get_setting("checksum-algorithm") == "'md5'"

        app.type_into(field, MD5_ABC[:-1] + "0")
        _wait_for_text(app, "The checksums differ", "a wrong digest matched")
        app.type_into(field, "not a digest")
        _wait_for_text(app, "This is not a checksum", "text that is no digest was taken for one")


@NEEDS_KEYBOARD
def test_of_several_files_the_one_a_pasted_digest_is_of_is_named():
    with App(files={"abc.txt": "abc", "other.txt": "other"}) as app:
        app.focus_row("abc.txt")
        app.mark_current_row()
        app.mark_current_row()
        window = _open_checksums(app, "Checksums of 2 files")
        field = app.find("text", "Compare with", root=window, depth=DIALOG_DEPTH)
        app.type_into(field, SHA256_ABC)
        _wait_for_text(app, 'Matches "abc.txt"', "the file was not named")
        app.type_into(field, SHA256_ABC[:-1] + "0")
        _wait_for_text(app, "Matches none of the files", "a wrong digest matched a file")


@NEEDS_KEYBOARD
def test_the_checksums_are_saved_as_sha256sum_writes_them(monkeypatch):
    """Beside the files, under the name of their folder, in the form `sha256sum -c` reads —
    which the test runs on it.

    The file chooser is GTK's own, in the application, and not the portal's — which is
    another process (Nautilus's, on GNOME 50) and the one users see: it looks for computers
    on the network as it opens, gvfs starts `wsdd` for that, and `wsdd` outlived the test
    session and, confined by AppArmor, could not be killed from it. GTK's own does the
    same through gvfs, so GIO is kept to local files as well. What is tested — the name
    offered, the folder, what is written — is the window's either way."""
    monkeypatch.setenv("GDK_DEBUG", "no-portals")
    monkeypatch.setenv("GIO_USE_VFS", "local")
    with App(files={"box/abc.txt": "abc", "box/other.txt": "other"}) as app:
        app.focus_row("box")
        app.press("Return")
        app.wait_for_file_in_panel("abc.txt")
        app.press("a", mods=["ctrl"])
        window = _open_checksums(app, "Checksums of 2 files")
        _wait_for_text(app, SHA256_ABC, "no SHA-256")
        app.click("Save…", root=window, depth=DIALOG_DEPTH)
        chooser = app.wait_for_dialog("Save the checksums")
        app.press("Return")
        app.wait_for_dialog_closed("Save the checksums")
        saved = app.path("box", "box.sha256")
        # Said once it is written: the file is there, and empty, a moment before.
        _wait_for_text(app, f'The checksums are saved to "{saved}"', "no word of where")
        with open(saved) as text:
            assert text.read().splitlines()[0] == f"{SHA256_ABC}  abc.txt"
        if shutil.which("sha256sum"):
            check = subprocess.run(["sha256sum", "-c", "box.sha256"], cwd=app.path("box"), capture_output=True)
            assert check.returncode == 0, check.stdout

        # And the window checks by what it saved. Closed as its X closes it: on Wayland
        # the keyboard comes back to it a moment after the chooser has gone.
        app.close_dialog_gracefully("Checksums of 2 files")
        app.wait_for_dialog_closed("Checksums of 2 files")
        app.wait_for_file_in_panel("box.sha256")
        # The menu key's menu is the marks' while there are any.
        app.press("a", mods=["ctrl", "shift"])
        _open_menu_on(app, "box.sha256")
        app.click_menu_item("Verify the checksums")
        app.wait_for_dialog('Checking by "box.sha256"')
        _wait_for_text(app, "All 2 files match", "the saved list did not check")


@NEEDS_KEYBOARD
def test_the_files_a_list_names_are_checked_against_it():
    """A list naming a file as it is, one changed since, one gone and a line that is none:
    each row says which, and the summary counts them. Only a list is offered for this."""
    listing = (
        f"{SHA256_ABC}  abc.txt\n"
        f"SHA256 (changed.txt) = {SHA256_ABC}\n"
        f"{SHA256_ABC}  sub/gone.txt\n"
        "no line of a list\n"
    )
    with App(files={"abc.txt": "abc", "changed.txt": "abd", "SHA256SUMS": listing}) as app:
        _open_menu_on(app, "abc.txt")
        assert "Verify the checksums" not in app.menu_texts()
        app.press("Escape")
        app.wait_for_menu_closed()

        _open_menu_on(app, "SHA256SUMS")
        app.click_menu_item("Verify the checksums")
        app.wait_for_dialog('Checking by "SHA256SUMS"')
        for line in [
            "1 file matches",
            "1 file does not match",
            "1 file is not found",
            "1 line of the list was not understood",
        ]:
            _wait_for_text(app, line, f"the summary does not say {line!r}")
        texts = app.secondary_window_labels(depth=DIALOG_DEPTH)
        assert "sub/gone.txt" in texts and "Not found" in texts

# --- quick search -------------------------------------------------------------------

QUICK_SEARCH_LISTING = dict(
    files=["alpha.txt", "beta.txt", "Beta2.log", "gamma.log"], dirs=["bin", "box"]
)


def _searched(app, text, found=True):
    _wait_until(
        lambda: app.quick_search() == (text, found),
        f"the quick search shows {app.quick_search()}, not {(text, found)}",
    )


def _no_search(app):
    _wait_until(lambda: app.quick_search() is None, f"the quick search stayed: {app.quick_search()}")


@NEEDS_KEYBOARD
def test_typing_a_name_puts_the_cursor_on_it():
    """The first name that begins so, in the list's order — folders first — and the cursor
    on it, so that F3, and with nothing marked the rest, act on it."""
    with App(**QUICK_SEARCH_LISTING) as app:
        assert app.quick_search() is None
        app.press("b")
        _searched(app, "b")
        assert app.focused_row() == "bin"
        assert not app.selection_active(), "a folder is not for viewing"
        app.press("e")
        _searched(app, "be")
        assert app.focused_row() == "beta.txt"
        assert app.selection_active(), "the cursor is not on the file found"


@NEEDS_KEYBOARD
def test_down_and_up_walk_the_matches_and_escape_ends_the_search():
    """Case aside, and no wrapping round past the last; after Escape an arrow is an arrow."""
    with App(**QUICK_SEARCH_LISTING) as app:
        app.press("b")
        _searched(app, "b")
        walk = []
        for _ in range(4):
            app.press("Down")
            walk.append(app.focused_row())
        assert walk == ["box", "beta.txt", "Beta2.log", "Beta2.log"]
        app.press("Up")
        assert app.focused_row() == "beta.txt"

        app.press("Escape")
        _no_search(app)
        assert app.focused_row() == "beta.txt"
        app.press("Up")
        assert app.focused_row() == "alpha.txt", "Up went to a match, not to the row above"


@NEEDS_KEYBOARD
def test_a_name_nothing_begins_with_is_marked_and_backspace_takes_it_back():
    with App(**QUICK_SEARCH_LISTING) as app:
        app.press("b")
        app.press("z")
        _searched(app, "bz", found=False)
        assert app.focused_row() == "bin", "the cursor moved for a name that is not there"
        app.press("BackSpace")
        _searched(app, "b")
        app.press("BackSpace")
        _no_search(app)
        assert app.focused_row() == "bin"


@NEEDS_KEYBOARD
def test_enter_opens_what_was_found():
    with App(**QUICK_SEARCH_LISTING) as app:
        app.press("b")
        app.press("o")
        _searched(app, "bo")
        app.press("Return")
        _wait_for_path(app, os.path.join(app.home, "box"))
        assert app.quick_search() is None


@NEEDS_KEYBOARD
def test_leaving_the_list_ends_the_search_and_a_slash_starts_a_path():
    with App(**QUICK_SEARCH_LISTING) as app:
        app.press("b")
        _searched(app, "b")
        app.press("Tab")
        _no_search(app)

        app.press("Tab")
        app.press("a")
        _searched(app, "a")
        app.press("slash")
        _wait_for_path(app, "/")
        assert app.quick_search() is None


# --- watching the folder ------------------------------------------------------------


def test_a_file_made_elsewhere_appears_and_a_deleted_one_goes(app):
    """Both panels stand in the folder, and both follow it."""
    with open(os.path.join(app.home, "aaa.txt"), "w") as made:
        made.write("made by somebody else")
    _wait_until(lambda: "aaa.txt" in app.panel_files(0), f"the left panel has {app.panel_files(0)}")
    _wait_until(lambda: "aaa.txt" in app.panel_files(1), f"the right panel has {app.panel_files(1)}")
    os.remove(os.path.join(app.home, "gamma.log"))
    _wait_until(lambda: "gamma.log" not in app.panel_files(0), f"the left panel has {app.panel_files(0)}")
    assert ".hidden" not in app.panel_files(0)


@NEEDS_KEYBOARD
def test_the_cursor_and_the_marks_stay_through_changes_made_elsewhere(app):
    """A row above coming in shifts nothing; the marked row under the cursor changing — a
    file being written — comes back marked and with the cursor, not on ".." or beside it."""
    app.press("b")
    app.press("e")
    app.press("Escape")
    _no_search(app)
    app.mark_current_row()
    app.press("Up")
    with open(os.path.join(app.home, "aaa.txt"), "w") as made:
        made.write("x")
    _wait_until(lambda: "aaa.txt" in app.panel_files(0), f"the panel has {app.panel_files(0)}")
    assert app.focused_row() == "beta.txt"
    assert app.marked_rows(0) == ["beta.txt"]

    size = app.row_cells("beta.txt")[2]
    with open(os.path.join(app.home, "beta.txt"), "a") as grown:
        grown.write("a good deal longer than it was")

    # The replaced row reaches AT-SPI with the next layout: between the two, it is not there.
    def new_size():
        sizes = [cells[2] for cells in app.panel_rows(0) if cells[0] == "beta.txt"]
        return sizes[0] if sizes else None

    _wait_until(lambda: new_size() not in (None, size), "the size never changed")
    _wait_until(lambda: app.focused_row() == "beta.txt", f"the cursor is on {app.focused_row()}")
    assert app.marked_rows(0) == ["beta.txt"]


@NEEDS_KEYBOARD
@pytest.mark.parametrize("style", ["marks", "selection"])
@pytest.mark.parametrize("behind", ["history", "question"])
def test_the_keyboard_comes_back_to_a_list_that_changed_behind_a_window(behind, style):
    """The cursor's row is replaced, or goes, while another window has the keyboard. It used
    to come back to the volumes dropdown, and no arrow moved the cursor any more."""
    names = ["a.txt", "b.txt", "c.txt", "d.txt"]
    with App(files=names, settings={"selection-style": f"'{style}'"}) as app:

        def with_a_window_up(change, expected):
            if behind == "history":
                _open_history(app)
            else:
                app.press("F8")
                app.find("push button", "Cancel", root=app.app_root())
            change()
            _wait_until(expected, "the list did not follow the change")
            if behind == "history":
                app.close_dialog_gracefully("History")
                app.wait_for_dialog_closed("History")
            else:
                app.click("Cancel", root=app.app_root())

        def grow():
            with open(app.path("b.txt"), "a") as file:
                file.write("x" * 5000)

        app.focus_row("b.txt")
        before = app.row_cells("b.txt")
        with_a_window_up(grow, lambda: app.row_cells("b.txt") != before)
        _wait_until(lambda: app.focused_row() == "b.txt", "the keyboard left the changed row")

        with_a_window_up(
            lambda: os.remove(app.path("b.txt")), lambda: "b.txt" not in app.panel_files(0)
        )
        _wait_until(lambda: app.focused_row() == "c.txt", "the keyboard left the list with its row")
        app.focus_row("d.txt")  # The arrows move the cursor.


@NEEDS_KEYBOARD
def test_a_folder_deleted_under_the_panel_leads_up_to_where_it_was():
    with App(dirs=["sub/inner"]) as app:
        app.focus_row("sub")
        app.press("Return")
        _wait_for_path(app, os.path.join(app.home, "sub"))
        shutil.rmtree(os.path.join(app.home, "sub"))
        _wait_for_path(app, app.home)
        assert app.find("label", 'The folder "sub" is no longer there') is not None


@NEEDS_KEYBOARD
def test_a_toast_and_the_properties_show_a_name_that_looks_like_markup():
    """libadwaita reads a toast and a row as markup unless told not to: about a folder `R&D`
    the toast came up empty, and so did the location of a file in it."""
    folder = "R&D <new>"
    with App(files={f"{folder}/a.txt": "hello"}) as app:
        app.focus_row(folder)
        app.press("Return")
        _wait_for_path(app, app.path(folder))
        app.focus_row("a.txt")
        app.press("Return", mods=["alt"])
        title = 'Properties of "a.txt"'
        assert _property(app, title, "Location") == app.path(folder)
        app.press("Escape")
        app.wait_for_dialog_closed(title)

        shutil.rmtree(app.path(folder))
        _wait_for_path(app, app.home)
        assert app.find("label", f'The folder "{folder}" is no longer there') is not None


# --- drag and drop ------------------------------------------------------------------
#
# Real drags, through XTEST: AT-SPI has no coordinates to give, so `row_geometry` measures
# the rows off the screen. GTK drags between widgets of one application on X11 as it does
# under Wayland between applications; how Mutter narrows the actions down is the half
# only a live session shows.

DND_LISTING = dict(
    files=["alpha.txt", "beta.txt", "gamma.log", "box/x", "dest/inner/y", "dest/note.txt"]
)


def _measure_and_open_dest(app):
    """The rows' geometry, and the right panel in `dest`, the left one active."""
    geometry = app.row_geometry("box", "alpha.txt")
    app.press("Tab")
    app.press("d")
    app.press("e")
    app.press("Return")
    _wait_for_path(app, os.path.join(app.home, "dest"), side=1)
    app.press("Tab")
    return geometry


def _in_dest(app, *names):
    return all(os.path.exists(os.path.join(app.home, "dest", name)) for name in names)


@NEEDS_KEYBOARD
def test_files_dragged_to_the_other_panel_are_copied():
    """The marks go, both files of them, though only one row was pressed; copied, they are
    marked no longer."""
    with App(**DND_LISTING) as app:
        geometry = _measure_and_open_dest(app)
        app.press("a")
        app.press("l")
        app.press("Escape")
        app.mark_current_row()
        app.mark_current_row()
        assert app.marked_rows(0) == ["alpha.txt", "beta.txt"]
        app.drag(app.row_point(geometry, "alpha.txt"), app.empty_point(geometry, side=1))
        _wait_until(lambda: _in_dest(app, "alpha.txt", "beta.txt"), "nothing was copied")
        assert os.path.exists(os.path.join(app.home, "alpha.txt"))
        _wait_until(lambda: "beta.txt" in app.panel_files(1), f"the panel has {app.panel_files(1)}")
        _wait_until(lambda: app.marked_rows(0) == [], f"still marked: {app.marked_rows(0)}")


@NEEDS_KEYBOARD
def test_shift_moves_and_a_folders_row_takes_the_drop():
    with App(**DND_LISTING) as app:
        geometry = _measure_and_open_dest(app)
        app.drag(
            app.row_point(geometry, "alpha.txt"),
            app.row_point(geometry, "inner", side=1),
            mods=["shift"],
        )
        _wait_until(lambda: _in_dest(app, "inner/alpha.txt"), "nothing reached the folder")
        assert not os.path.exists(os.path.join(app.home, "alpha.txt"))
        _wait_until(lambda: "alpha.txt" not in app.panel_files(0), "the left panel kept it")


@NEEDS_KEYBOARD
def test_the_setting_moves_a_drop_within_a_disk():
    with App(**DND_LISTING, settings={"drop-action": "'by-location'"}) as app:
        geometry = _measure_and_open_dest(app)
        app.drag(app.row_point(geometry, "alpha.txt"), app.empty_point(geometry, side=1))
        _wait_until(lambda: _in_dest(app, "alpha.txt"), "nothing was moved")
        assert not os.path.exists(os.path.join(app.home, "alpha.txt"))


@NEEDS_KEYBOARD
def test_a_drop_goes_by_where_it_is_let_go_and_not_by_the_places_on_the_way():
    """On Wayland the compositor says back what the first place came to, and every place after it
    was taken for the same: a file led over a folder of another disk and let go on its own was
    copied, and one led the other way was moved off its disk."""
    with tempfile.TemporaryDirectory(dir="/dev/shm") as another_disk:
        listing = dict(DND_LISTING, links={"dest/far": another_disk})
        with App(**listing, settings={"drop-action": "'by-location'"}) as app:
            geometry = _measure_and_open_dest(app)
            far = app.row_point(geometry, "far", side=1)
            here = app.empty_point(geometry, side=1)
            app.drag(app.row_point(geometry, "alpha.txt"), here, over=[far])
            _wait_until(lambda: _in_dest(app, "alpha.txt"), "nothing reached the folder")
            app.wait_for_operations_done()
            assert not app.exists("alpha.txt"), "copied, and within one disk"

            far = app.row_point(geometry, "far", side=1)
            here = app.empty_point(geometry, side=1)
            app.drag(app.row_point(geometry, "beta.txt"), far, over=[here])
            _wait_until(lambda: _in_dest(app, "far/beta.txt"), "nothing reached the other disk")
            app.wait_for_operations_done()
            assert app.exists("beta.txt"), "moved, and onto another disk"


@NEEDS_KEYBOARD
def test_the_setting_moves_a_file_of_another_program_within_a_disk_too():
    """What such a drag carries takes a moment to read. The panel said "a copy" until then, and
    on Wayland a copy it stayed. With Ctrl held it is one all the same."""
    with App(**DND_LISTING, settings={"drop-action": "'by-location'"}) as app:
        geometry = _measure_and_open_dest(app)
        there = app.empty_point(geometry, side=1)
        with app.another_program("alpha.txt") as (point, heard):
            app.drag(point, there)
            _wait_until(lambda: _in_dest(app, "alpha.txt"), "nothing reached the folder")
            app.wait_for_operations_done()
            assert not app.exists("alpha.txt"), "copied, and within one disk"
            _wait_until(heard, "the other program's drag never ended")
            assert heard() == ["kept"]
        # The pointer is there before what the drag carries has been read, and then stands still —
        # on X11 after one move more, without which GTK's source does not find the window.
        with app.another_program("gamma.log") as (point, _):
            begun = (point[0] + 30, point[1])
            found = [(there[0] - 5, there[1])] if display_kind() == "x11" else []
            app.drag(point, there, over=[begun, *found], steps=1)
            _wait_until(lambda: _in_dest(app, "gamma.log"), "nothing reached the folder")
            app.wait_for_operations_done()
            assert not app.exists("gamma.log"), "copied, let go where it came in"
        with app.another_program("beta.txt") as (point, _):
            app.drag(point, there, mods=["ctrl"])
            _wait_until(lambda: _in_dest(app, "beta.txt"), "nothing reached the folder")
            app.wait_for_operations_done()
            assert app.exists("beta.txt"), "moved, with Ctrl held"


@NEEDS_KEYBOARD
def test_the_setting_asks_before_moving_as_f6_does():
    """Its own switch: a move asks while a copy, its switch off, does not."""
    with App(**DND_LISTING, settings={"drop-move-asks": "true"}) as app:
        geometry = _measure_and_open_dest(app)
        app.drag(app.row_point(geometry, "alpha.txt"), app.empty_point(geometry, side=1), mods=["shift"])
        dialog = app.wait_for_dialog("Move files")
        app.click("Move", root=dialog)
        _wait_until(lambda: _in_dest(app, "alpha.txt"), "nothing was moved")
        assert not os.path.exists(os.path.join(app.home, "alpha.txt"))

        _wait_until(lambda: "alpha.txt" not in app.panel_files(0), "the left panel kept it")
        app.drag(app.row_point(geometry, "beta.txt"), app.empty_point(geometry, side=1))
        _wait_until(lambda: _in_dest(app, "beta.txt"), "the copy asked, or did nothing")
        assert os.path.exists(os.path.join(app.home, "beta.txt"))


@NEEDS_KEYBOARD
def test_another_program_is_not_told_that_its_files_were_moved():
    """A program told so deletes them, as GTK has it do: for GTK whoever took them has them by
    then, and here they are moved only after that. The file was gone from both places, and on X11,
    with the question before a move, it went before the question was answered."""
    with App(**DND_LISTING, settings={"drop-move-asks": "true"}) as app:
        geometry = _measure_and_open_dest(app)
        there = app.empty_point(geometry, side=1)
        with app.another_program("alpha.txt") as (point, heard):
            app.drag(point, there, mods=["shift"])
            dialog = app.wait_for_dialog("Move files")
            _wait_until(heard, "the other program's drag never ended")
            app.click("Cancel", root=dialog)
            app.wait_for_dialog_closed("Move files")
            assert heard() == ["kept"]
            assert app.exists("alpha.txt")

        app.set_setting("drop-move-asks", "false")
        with app.another_program("alpha.txt") as (point, heard):
            app.drag(point, there, mods=["shift"])
            _wait_until(lambda: _in_dest(app, "alpha.txt"), "nothing was moved")
            _wait_until(heard, "the other program's drag never ended")
            assert heard() == ["kept"]
            assert not app.exists("alpha.txt")

        # What was left out of the answer is left out for that one drop.
        app.wait_for_operations_done()
        app.drag(app.row_point(geometry, "beta.txt"), there, mods=["shift"])
        _wait_until(lambda: _in_dest(app, "beta.txt"), "nothing was moved out of the panel")
        assert not app.exists("beta.txt")


@NEEDS_KEYBOARD
def test_a_drop_on_a_folder_with_a_backslash_in_its_name_goes_there():
    """The dialog read its own field as if it had been typed, where a backslash is an escape:
    the file went to the folder beside, and nothing said so."""
    listing = dict(files=[*DND_LISTING["files"], "dest/a\\b/x", "dest/ab/x"])
    with App(**listing, settings={"drop-move-asks": "true"}) as app:
        geometry = _measure_and_open_dest(app)
        app.drag(
            app.row_point(geometry, "alpha.txt"),
            app.row_point(geometry, "a\\b", side=1),
            mods=["shift"],
        )
        dialog = app.wait_for_dialog("Move files")
        app.click("Move", root=dialog)
        _wait_until(lambda: not app.exists("alpha.txt"), "nothing was moved")
        app.wait_for_operations_done()
        assert _in_dest(app, "a\\b/alpha.txt"), sorted(os.listdir(app.path("dest", "ab")))


@NEEDS_KEYBOARD
def test_the_setting_asks_before_copying_as_f5_does():
    with App(**DND_LISTING, settings={"drop-asks": "true"}) as app:
        geometry = _measure_and_open_dest(app)
        app.drag(app.row_point(geometry, "alpha.txt"), app.empty_point(geometry, side=1))
        dialog = app.wait_for_dialog("Copy files")
        app.click("Cancel", root=dialog)
        app.wait_for_dialog_closed("Copy files")
        assert not _in_dest(app, "alpha.txt")


@NEEDS_KEYBOARD
def test_a_drop_where_the_files_already_are_does_nothing():
    """Onto its own panel's folder, and onto the other panel's "..", which is that folder
    too: no copy, no question about a conflict."""
    with App(**DND_LISTING) as app:
        geometry = _measure_and_open_dest(app)
        before = sorted(os.listdir(app.home))
        windows = app.window_titles()
        app.drag(app.row_point(geometry, "alpha.txt"), app.empty_point(geometry, side=0))
        app.drag(app.row_point(geometry, "alpha.txt"), app.row_point(geometry, "..", side=1))
        time.sleep(1.5)
        assert sorted(os.listdir(app.home)) == before
        assert app.window_titles() == windows
        assert not _in_dest(app, "alpha.txt")


@NEEDS_KEYBOARD
@NEEDS_ARCHIVES
def test_an_archive_takes_no_drop_and_gives_copies():
    with App(
        files=["alpha.txt", "beta.txt"],
        archives={"backup.zip": {"top.txt": "hello from the archive"}},
    ) as app:
        geometry = app.row_geometry("alpha.txt", "beta.txt")
        app.press("Tab")
        app.press("b")
        app.press("a")
        app.press("Return")
        _wait_until(lambda: "top.txt" in app.panel_files(1), f"the archive shows {app.panel_files(1)}")
        app.press("Tab")

        app.drag(app.row_point(geometry, "alpha.txt"), app.empty_point(geometry, side=1))
        time.sleep(1.5)
        assert "alpha.txt" not in app.panel_files(1)

        # Asked with the right button, it offers no move: an archive is read-only.
        app.drag(
            app.row_point(geometry, "top.txt", side=1), app.empty_point(geometry, side=0), button=3
        )
        assert [(item.text, item.sensitive) for item in app.menu_items()] == DROP_MENU_OUT_OF_ARCHIVE
        app.click_menu_item("Cancel")
        app.wait_for_menu_closed()
        assert not os.path.exists(os.path.join(app.home, "top.txt"))

        app.drag(app.row_point(geometry, "top.txt", side=1), app.empty_point(geometry, side=0))
        _wait_until(
            lambda: os.path.exists(os.path.join(app.home, "top.txt")), "nothing came out of the archive"
        )


DROP_MENU = [("Copy here", True), ("Move here", True), ("Cancel", True)]
DROP_MENU_OUT_OF_ARCHIVE = [("Copy here", True), ("Move here", False), ("Cancel", True)]


@NEEDS_KEYBOARD
def test_a_right_click_with_the_mouse_opens_the_menu():
    """The menu opens on the release, and the press is no longer claimed — a drag may
    have it — so this is the click itself, through XTEST, not the Menu key."""
    with App(**DND_LISTING) as app:
        geometry = app.row_geometry("box", "alpha.txt")
        app.mouse_click(app.row_point(geometry, "gamma.log"), button=3)
        assert [item.text for item in app.menu_items()] == FILE_MENU
        app.press("Escape")
        app.wait_for_menu_closed()
        assert app.focused_row() == "gamma.log"


@NEEDS_KEYBOARD
def test_a_right_click_with_shift_offers_delete_permanently():
    """The menu starts as the click found Shift — through the press's own state."""
    with App(**DND_LISTING) as app:
        geometry = app.row_geometry("box", "alpha.txt")
        with app.hold(["shift"]):
            app.mouse_click(app.row_point(geometry, "gamma.log"), button=3)
            assert _deleting(app) == ["Delete permanently"]
        app.press("Escape")
        app.wait_for_menu_closed()


@NEEDS_KEYBOARD
def test_a_right_button_drag_asks_what_to_do():
    with App(**DND_LISTING) as app:
        geometry = _measure_and_open_dest(app)
        app.drag(app.row_point(geometry, "alpha.txt"), app.empty_point(geometry, side=1), button=3)
        assert [(item.text, item.sensitive) for item in app.menu_items()] == DROP_MENU
        app.click_menu_item("Move here")
        _wait_until(lambda: _in_dest(app, "alpha.txt"), "nothing was moved")
        assert not os.path.exists(os.path.join(app.home, "alpha.txt"))


# --- marks ------------------------------------------------------------------------
#
# The cursor is one thing and the marks another, as in Total Commander and Midnight
# Commander: the operations take what is marked, or, with nothing marked, the row under the
# cursor. A mark is read off the name cell's description (`App.marked_rows`).


@NEEDS_KEYBOARD
def test_insert_and_space_mark_the_row_and_move_down(app):
    """The row under the cursor is marked and the cursor goes on to the next; again, and the
    mark comes off. ".." is never marked — the cursor only moves on."""
    app.mark_current_row()
    _wait_until(lambda: app.focused_row() == "subdir", f"the cursor is on {app.focused_row()}")
    assert app.marked_rows(0) == []
    app.mark_current_row()
    app.press("space")
    _wait_until(lambda: app.focused_row() == "beta.txt", f"the cursor is on {app.focused_row()}")
    assert app.marked_rows(0) == ["subdir", "alpha.txt"]
    app.press("Up")
    app.press("space")
    _wait_until(lambda: app.marked_rows(0) == ["subdir"], f"marked: {app.marked_rows(0)}")


@NEEDS_KEYBOARD
def test_shift_with_the_keys_that_move_marks_what_the_cursor_passes(app):
    """The row left is marked and the row landed on is not; End takes the last row too; and
    a row passed over again is unmarked — each press turns over what it passes."""
    app.focus_row("subdir")
    app.press("Down", mods=["shift"])
    app.press("Down", mods=["shift"])
    _wait_until(lambda: app.focused_row() == "beta.txt", f"the cursor is on {app.focused_row()}")
    assert app.marked_rows(0) == ["subdir", "alpha.txt"]
    app.press("End", mods=["shift"])
    _wait_until(
        lambda: app.marked_rows(0) == ["subdir", "alpha.txt", "beta.txt", "gamma.log"],
        f"marked: {app.marked_rows(0)}",
    )
    app.press("Home")
    app.focus_row("subdir")
    app.press("Down", mods=["shift"])
    _wait_until(
        lambda: app.marked_rows(0) == ["alpha.txt", "beta.txt", "gamma.log"],
        f"marked: {app.marked_rows(0)}",
    )


@NEEDS_KEYBOARD
def test_shift_with_an_arrow_takes_back_what_the_one_before_did(app):
    """Down three with Shift marks three rows, and Up with Shift takes the last off again —
    whether Shift was let go in between or held throughout: each press turns over what it
    passes, as in Midnight Commander."""
    app.focus_row("subdir")
    for _ in range(3):
        app.press("Down", mods=["shift"])
    app.press("Up", mods=["shift"])
    _wait_until(lambda: app.focused_row() == "beta.txt", f"the cursor is on {app.focused_row()}")
    assert app.marked_rows(0) == ["subdir", "alpha.txt"]

    app.press("a", mods=["ctrl", "shift"])
    app.press("Home")
    app.focus_row("subdir")
    app.press_holding(["shift"], "Down", "Down", "Down", "Up")
    _wait_until(lambda: app.focused_row() == "beta.txt", f"the cursor is on {app.focused_row()}")
    assert app.marked_rows(0) == ["subdir", "alpha.txt"]


@NEEDS_KEYBOARD
def test_ctrl_a_marks_everything_and_ctrl_shift_a_nothing(app):
    app.press("a", mods=["ctrl"])
    _wait_until(
        lambda: app.marked_rows(0) == ["subdir", "alpha.txt", "beta.txt", "gamma.log"],
        f"marked: {app.marked_rows(0)}",
    )
    app.press("a", mods=["ctrl", "shift"])
    _wait_until(lambda: app.marked_rows(0) == [], f"marked: {app.marked_rows(0)}")


# Marking a group by its names: Num+, Num− and Num*, as in Total Commander. The rows, in
# the panel's order: the folder, then the files, case aside.
MARK_GROUP = "Mark by Pattern"
UNMARK_GROUP = "Unmark by Pattern"
GROUP_FILES = ["alpha.txt", "beta.txt", "a1", "a2.log", "Notes.TXT"]
GROUP_DIRS = ["docs.txt"]
EVERY_ROW = ["docs.txt", "a1", "a2.log", "alpha.txt", "beta.txt", "Notes.TXT"]


def _group_dialog(app, key="KP_Add", title=MARK_GROUP):
    """Opens Num+'s dialog, or Num−'s, and hands it back with its field."""
    app.press(key)
    dialog = app.wait_for_dialog(title)
    return dialog, app.find("text", root=dialog)


def _flip(app, dialog, name):
    app.find("check box", name, root=dialog, depth=DIALOG_DEPTH).do_action(0)


def _marked_are(app, names):
    _wait_until(lambda: app.marked_rows(0) == names, f"marked: {app.marked_rows(0)}, not {names}")


@NEEDS_KEYBOARD
def test_num_plus_marks_the_names_that_fit_the_masks():
    """Num+ asks for masks and says, as they are typed, how many rows they take — case
    aside, a folder too; Enter marks those and leaves the marks already there. Escape
    marks nothing."""
    with App(files=GROUP_FILES, dirs=GROUP_DIRS) as app:
        dialog, field = _group_dialog(app)
        app.type_into(field, "*")
        app.press("Escape")
        app.wait_for_dialog_closed(MARK_GROUP)
        assert app.marked_rows(0) == []

        app.focus_row("a1")
        app.mark_current_row()
        dialog, field = _group_dialog(app)
        app.type_into(field, "*")
        _verdict_says(app, dialog, "6 names fit")
        app.type_into(field, "*.txt")
        _verdict_says(app, dialog, "4 names fit")
        app.type_into(field, "*.md")
        _verdict_says(app, dialog, "No name fits")
        assert not _sensitive(app.find("push button", "Mark", root=dialog))
        app.type_into(field, "*.txt; *.log")
        _verdict_says(app, dialog, "5 names fit")
        app.press("Return")
        app.wait_for_dialog_closed(MARK_GROUP)
        _marked_are(app, EVERY_ROW)


@NEEDS_KEYBOARD
def test_num_plus_takes_a_regular_expression_and_says_what_is_wrong_with_one():
    """With the switch on, the field is a regular expression, found anywhere in a name; one
    that is not greys the button and says why. The switch and the pattern are there again
    the next time."""
    with App(files=GROUP_FILES, dirs=GROUP_DIRS) as app:
        dialog, field = _group_dialog(app)
        _flip(app, dialog, "Regular expression")
        app.type_into(field, "a(")
        _verdict_says(app, dialog, "Not a valid regular expression: unclosed group")
        assert not _sensitive(app.find("push button", "Mark", root=dialog))
        app.type_into(field, r"^a\d")
        _verdict_says(app, dialog, "2 names fit")
        app.click("Mark", root=dialog)
        app.wait_for_dialog_closed(MARK_GROUP)
        _marked_are(app, ["a1", "a2.log"])
        assert app.get_setting("mark-pattern-regex") == "true"

        dialog, field = _group_dialog(app)
        regex = app.find("check box", "Regular expression", root=dialog, depth=DIALOG_DEPTH)
        assert _has_state(regex, "CHECKED")
        assert app.field_text(field) == r"^a\d"
        _flip(app, dialog, "Match case")
        app.type_into(field, "TXT$")
        _verdict_says(app, dialog, "1 name fits")
        app.press("Return")
        _marked_are(app, ["a1", "a2.log", "Notes.TXT"])


@NEEDS_KEYBOARD
def test_num_minus_unmarks_the_group_and_num_star_turns_the_marks_over():
    """Num− takes the marks off what fits and leaves the rest; Num* turns every mark over,
    ".." aside. With "files only" both leave the folder as it is."""
    with App(files=GROUP_FILES, dirs=GROUP_DIRS) as app:
        app.press("a", mods=["ctrl"])
        _marked_are(app, EVERY_ROW)
        dialog, field = _group_dialog(app, "KP_Subtract", UNMARK_GROUP)
        app.type_into(field, "*.txt")
        app.click("Unmark", root=dialog)
        app.wait_for_dialog_closed(UNMARK_GROUP)
        _marked_are(app, ["a1", "a2.log"])

        app.press("KP_Multiply")
        _marked_are(app, ["docs.txt", "alpha.txt", "beta.txt", "Notes.TXT"])

        dialog, field = _group_dialog(app, "KP_Subtract", UNMARK_GROUP)
        _flip(app, dialog, "Files only")
        _verdict_says(app, dialog, "3 names fit")
        app.press("Return")
        _marked_are(app, ["docs.txt"])
        assert app.get_setting("mark-pattern-files-only") == "true"
        app.press("KP_Multiply")
        _marked_are(app, EVERY_ROW)


@NEEDS_KEYBOARD
def test_the_folders_menu_marks_by_pattern_too():
    """The folder's menu offers the three, and its item opens the same dialog. From the
    keyboard it is the menu of ".." while nothing is marked: with marks, the menu is
    theirs."""
    with App(files=GROUP_FILES, dirs=GROUP_DIRS) as app:
        app.press("Home")
        app.open_context_menu()
        app.click_menu_item("Invert Marks")
        _marked_are(app, EVERY_ROW)
        app.press("a", mods=["ctrl", "shift"])
        _marked_are(app, [])

        app.open_context_menu()
        app.click_menu_item("Mark by Pattern…")
        dialog = app.wait_for_dialog(MARK_GROUP)
        app.type_into(app.find("text", root=dialog), "a*")
        app.press("Return")
        _marked_are(app, ["a1", "a2.log", "alpha.txt"])


@NEEDS_KEYBOARD
def test_num_plus_adds_to_nautilus_s_selection():
    """In Nautilus's way the group joins the selection, and F5 takes the lot."""
    with App(
        files=["alpha.txt", "beta.txt", "gamma.log"],
        dirs=["subdir"],
        settings={"selection-style": "'selection'"},
    ) as app:
        _right_panel_into_subdir(app)
        app.focus_row("gamma.log")
        dialog, field = _group_dialog(app)
        app.type_into(field, "*.txt")
        app.press("Return")
        app.wait_for_dialog_closed(MARK_GROUP)
        app.press("F5")
        copy = app.wait_for_dialog("Copy files")
        app.click("Copy", root=copy)
        _wait_until(
            lambda: sorted(os.listdir(app.path("subdir"))) == ["alpha.txt", "beta.txt", "gamma.log"],
            f"copied: {sorted(os.listdir(app.path('subdir')))}",
        )


@NEEDS_KEYBOARD
def test_num_plus_types_into_the_path_entry(app):
    """In a text field the keypad's plus is a plus: no dialog."""
    app.press("l", mods=["ctrl"])
    _wait_until(lambda: _has_state(app.path_entry(0), "FOCUSED"), "the path entry never had the keyboard")
    app.press("KP_Add")
    _wait_until(lambda: app.panel_path().endswith("+"), f"the entry holds {app.panel_path()!r}")
    assert app.window_titles() == [""], f"a window opened: {app.window_titles()}"
    app.press("Escape")


@NEEDS_KEYBOARD
def test_f5_takes_the_marks_and_f3_the_row_under_the_cursor(app):
    """F5 copies what is marked, not the row the cursor is on; copied, it is marked no
    longer. F3 views the row under the cursor whatever is marked, as in Total Commander."""
    _right_panel_into_subdir(app)
    app.focus_row("alpha.txt")
    app.mark_current_row()
    app.focus_row("gamma.log")
    app.press("F5")
    dialog = app.wait_for_dialog("Copy files")
    app.click("Copy", root=dialog)
    _wait_until(lambda: app.exists("subdir", "alpha.txt"), "the marked file was not copied")
    app.wait_for_operations_done()
    assert sorted(os.listdir(app.path("subdir"))) == ["alpha.txt"]
    _wait_until(lambda: app.marked_rows(0) == [], f"still marked: {app.marked_rows(0)}")

    app.press("Home")
    app.focus_row("beta.txt")
    app.mark_current_row()
    assert app.focused_row() == "gamma.log"
    app.press("F3")
    _wait_until(
        lambda: any(t.startswith("View") and "gamma.log" in t for t in app.window_titles()),
        f"the viewer did not show gamma.log: {app.window_titles()}",
    )


@NEEDS_KEYBOARD
def test_marks_stay_through_a_refresh_and_go_with_the_folder(app):
    """The folder read again after F7 keeps its marks, by path; another folder starts with
    none, and coming back finds none either."""
    app.focus_row("alpha.txt")
    app.mark_current_row()
    _create_folder(app, "new")
    assert app.marked_rows(0) == ["alpha.txt"]

    app.press("Home")
    app.focus_row("subdir")
    app.press("Return")
    _wait_for_path(app, os.path.join(app.home, "subdir"))
    app.press("Left", mods=["alt"])
    _wait_for_path(app, app.home)
    app.wait_for_file_in_panel("alpha.txt")
    assert app.marked_rows(0) == []


@NEEDS_KEYBOARD
def test_a_space_typed_into_a_name_is_part_of_it():
    """While a name is being typed, Space is a letter of it and marks nothing."""
    with App(files=["a b.txt", "ab.txt"]) as app:
        app.press("a")
        app.press("space")
        _searched(app, "a ")
        assert app.focused_row() == "a b.txt"
        assert app.marked_rows(0) == []


@NEEDS_KEYBOARD
def test_a_row_right_clicked_beside_the_marks_is_the_menus_alone():
    """The menu of a row not marked is about that row, and the marks stay for the next F5;
    a drag of such a row carries it alone."""
    with App(**DND_LISTING) as app:
        geometry = _measure_and_open_dest(app)
        app.press("g")
        app.press("Escape")
        app.mark_current_row()
        assert app.marked_rows(0) == ["gamma.log"]

        app.mouse_click(app.row_point(geometry, "alpha.txt"), button=3)
        app.click_menu_item("Copy the path")
        app.wait_for_menu_closed()
        app.press("l", mods=["ctrl"])
        app.press("v", mods=["ctrl"])
        _wait_until(lambda: app.panel_path() == app.path("alpha.txt"), "the row's path was not copied")
        app.press("Escape")
        assert app.marked_rows(0) == ["gamma.log"]

        app.drag(app.row_point(geometry, "beta.txt"), app.empty_point(geometry, side=1))
        _wait_until(lambda: _in_dest(app, "beta.txt"), "nothing was copied")
        assert not _in_dest(app, "gamma.log"), "the marks went with a row that was not marked"
        assert app.marked_rows(0) == ["gamma.log"]


@NEEDS_KEYBOARD
def test_ctrl_shift_and_the_middle_button_mark_with_the_mouse():
    """Ctrl+click marks a row or unmarks it; Shift+click marks from the cursor to the row,
    or unmarks begun on a marked row, as Shift with the keys does; the middle button marks
    too. A plain click only moves the cursor, as in Midnight Commander — or, with the
    setting, takes the marks off, as in Total Commander's Windows mode."""
    with App(**DND_LISTING) as app:
        geometry = app.row_geometry("box", "alpha.txt")
        app.mouse_click(app.row_point(geometry, "alpha.txt"), mods=["ctrl"])
        _wait_until(lambda: app.marked_rows(0) == ["alpha.txt"], f"marked: {app.marked_rows(0)}")
        assert app.focused_row() == "alpha.txt"

        app.mouse_click(app.row_point(geometry, "beta.txt"))
        _wait_until(lambda: app.focused_row() == "beta.txt", f"the cursor is on {app.focused_row()}")
        assert app.marked_rows(0) == ["alpha.txt"]

        app.mouse_click(app.row_point(geometry, "gamma.log"), mods=["shift"])
        _wait_until(
            lambda: app.marked_rows(0) == ["alpha.txt", "beta.txt", "gamma.log"],
            f"marked: {app.marked_rows(0)}",
        )
        # From gamma.log, marked: the run takes the marks off.
        app.mouse_click(app.row_point(geometry, "alpha.txt"), mods=["shift"])
        _wait_until(lambda: app.marked_rows(0) == [], f"still marked: {app.marked_rows(0)}")

        app.mouse_click(app.row_point(geometry, "beta.txt"), mods=["ctrl"])
        app.mouse_click(app.row_point(geometry, "gamma.log"), button=2)
        _wait_until(
            lambda: app.marked_rows(0) == ["beta.txt", "gamma.log"], f"marked: {app.marked_rows(0)}"
        )

        app.set_setting("click-clears-marks", "true")
        time.sleep(0.5)
        app.mouse_click(app.row_point(geometry, "dest"))
        _wait_until(lambda: app.marked_rows(0) == [], f"still marked: {app.marked_rows(0)}")


@NEEDS_KEYBOARD
def test_nautilus_s_way_selects_with_the_cursor_and_insert_adds_to_it():
    """With `selection-style` at "selection" the arrows select, as in Nautilus, and Insert
    adds the row to the selection and goes on; F5 takes the selection. Switched back, the
    marks are there again."""
    with App(
        files=["alpha.txt", "beta.txt", "gamma.log"],
        dirs=["subdir"],
        settings={"selection-style": "'selection'"},
    ) as app:
        _right_panel_into_subdir(app)
        app.focus_row("alpha.txt")
        app.press("Insert")
        app.press("Insert")
        _wait_until(lambda: app.focused_row() == "gamma.log", f"the keyboard is on {app.focused_row()}")
        app.press("F5")
        dialog = app.wait_for_dialog("Copy files")
        app.click("Copy", root=dialog)
        _wait_until(lambda: app.exists("subdir", "beta.txt"), "the selection was not copied")
        app.wait_for_operations_done()
        assert sorted(os.listdir(app.path("subdir"))) == ["alpha.txt", "beta.txt"]
        assert app.marked_rows(0) == []

        app.set_setting("selection-style", "'marks'")
        time.sleep(0.5)
        app.press("Home")
        app.focus_row("alpha.txt")
        app.mark_current_row()
        _wait_until(lambda: app.marked_rows(0) == ["alpha.txt"], f"marked: {app.marked_rows(0)}")


@NEEDS_KEYBOARD
def test_the_marks_rows_are_greyed_in_nautilus_s_way():
    """Whether a click takes the marks off and their colour mean nothing without marks."""
    import gi
    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi

    with App(files=["a.txt"]) as app:
        window = _open_list_preferences(app)
        rows = []
        for role, name in [("check box", "A click takes the marks off"), ("toggle button", "Accent")]:
            row = app.find(role, name, root=window, depth=40)
            while row is not None and role_of(row) != "list item":
                row = row.get_parent()
            assert row is not None, f"{name} is in no row"
            assert row.get_state_set().contains(Atspi.StateType.SENSITIVE)
            rows.append(row)
        app.set_setting("selection-style", "'selection'")
        for row in rows:
            _wait_until(
                lambda: not row.get_state_set().contains(Atspi.StateType.SENSITIVE),
                "the row stayed sensitive",
            )


@NEEDS_KEYBOARD
def test_the_marks_colour_is_picked_from_swatches():
    """The accent, a swatch of GNOME's colours, or a colour of one's own — which has a swatch
    while it is the one. GTK's colour chooser itself is not driven. A toggle button that is
    down reports PRESSED, not CHECKED as a menu button does."""
    import gi
    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi

    def buttons():
        return app.find_all("toggle button", root=window, depth=40)

    def pressed():
        return {b.get_name() for b in buttons() if b.get_state_set().contains(Atspi.StateType.PRESSED)}

    def shown():
        return {b.get_name() for b in buttons()}

    with App(files=["a.txt"]) as app:
        window = _open_list_preferences(app)
        _wait_until(lambda: pressed() == {"Accent"}, f"pressed: {pressed()}")
        assert "Blue" in shown() and "Custom colour" not in shown()

        assert app.find("toggle button", "Blue", root=window, depth=40).do_action(0)
        _wait_until(lambda: app.get_setting("mark-color") == "'#3584e4'", app.get_setting("mark-color"))
        _wait_until(lambda: pressed() == {"Blue"}, f"pressed: {pressed()}")

        app.set_setting("mark-color", "'#123456'")
        _wait_until(lambda: pressed() == {"Custom colour"}, f"pressed: {pressed()}")
        app.set_setting("mark-color", "'accent'")
        _wait_until(
            lambda: pressed() == {"Accent"} and "Custom colour" not in shown(),
            f"pressed: {pressed()}, shown: {shown()}",
        )


# --- searching the tree -------------------------------------------------------------
#
# The dialog is driven over AT-SPI as it stands: its rows are `list item`s holding a `text`,
# a switch is a `check box` with a "toggle" action — a filter's included — and a number a
# `spin button` that takes a value. The dates' calendar is not driven; "between dates" is
# the unit tests' (`search::tests`).

SEARCH_TREE = dict(
    files={
        "top.txt": "nothing much",
        "notes.md": "a needle in here",
        "src/app/notes.txt": "a NEEDLE in capitals",
        "src/app/mod.rs": "fn main() {}",
        "src/deep/er/old.txt": "",
        "zeta.log": "z",
    },
    mtimes={"src/deep/er/old.txt": time.time() - 30 * 86400},
)


def _names(app, side=0):
    return sorted(app.panel_files(side))


def _pick(app, typed):
    """Puts the cursor on the row whose name begins with `typed`, through the quick search."""
    for letter in typed:
        app.press(letter)
    app.press("Escape")
    _no_search(app)


@NEEDS_KEYBOARD
def test_ctrl_f_and_alt_f7_open_the_search_in_the_panels_folder():
    with App(**SEARCH_TREE) as app:
        dialog = app.open_search()
        assert app.field_text(app.search_field(dialog, "Look in")) == app.home
        app.click("Cancel", root=dialog, depth=DIALOG_DEPTH)
        app.wait_for_dialog_closed("Find Files")
        # Under openbox nothing keeps Alt+F7; GNOME's window manager does, to move a
        # window, and the Wayland run's shell has it freed (wayland-session.sh).
        dialog = app.open_search("F7", ("alt",))
        app.press("Escape")
        app.wait_for_dialog_closed("Find Files")
        assert "Folder" not in app.panel_columns(0)


@NEEDS_KEYBOARD
def test_names_are_found_below_and_the_folder_column_says_where():
    with App(**SEARCH_TREE) as app:
        status = app.search("*.txt")
        # It says where the search began, the path being out of sight.
        assert status.startswith(f"*.txt in {app.home} · Found: 3"), status
        assert app.panel_columns(0)[:2] == ["Name", "Folder"]
        assert _names(app) == ["..", "notes.txt", "old.txt", "top.txt"]
        assert app.row_cells("notes.txt")[1] == "src/app"
        assert app.row_cells("old.txt")[1] == "src/deep/er"
        assert app.row_cells("top.txt")[1] == ""
        # The other panel is a folder still.
        assert "Folder" not in app.panel_columns(1)


@NEEDS_KEYBOARD
def test_the_properties_of_results_from_many_folders_name_none_of_them():
    """The window showed the first one's folder as the place of them all."""
    with App(**SEARCH_TREE) as app:
        app.search("*.txt")
        app.press("a", mods=["ctrl"])
        app.press("Return", mods=["alt"])
        window = app.wait_for_dialog("Properties of 3 items")
        rows = [row.get_name() for row in app.find_all("list item", root=window, depth=DIALOG_DEPTH)]
        assert "Contents" in rows and "Location" not in rows, rows


@NEEDS_KEYBOARD
def test_text_inside_finds_the_files_that_hold_it_case_aside_unless_asked():
    with App(**SEARCH_TREE) as app:
        app.search("", text="needle")
        assert _names(app) == ["..", "notes.md", "notes.txt"]
        dialog = app.open_search()
        app.search("", text="needle", switches=["Match case in the text"], dialog=dialog)
        _wait_until(lambda: _names(app) == ["..", "notes.md"], f"the panel has {_names(app)}")


@NEEDS_KEYBOARD
def test_the_size_and_the_date_narrow_the_search():
    with App(files={**SEARCH_TREE["files"], "big.bin": "x" * (2 << 20)}, mtimes=SEARCH_TREE["mtimes"]) as app:
        app.search("*.txt", switches=["Modified"])
        # A month-old file is not of the last 7 days.
        assert _names(app) == ["..", "notes.txt", "top.txt"], _names(app)
        dialog = app.open_search()
        app.search("", switches=["Modified", "Size"], numbers={"At least": 1}, dialog=dialog)
        _wait_until(lambda: _names(app) == ["..", "big.bin"], f"the panel has {_names(app)}")


@NEEDS_KEYBOARD
def test_a_panels_own_button_searches_in_that_panel():
    with App(**SEARCH_TREE) as app:
        app.press("Tab")
        app.press("s")
        app.press("Return")
        _wait_for_path(app, os.path.join(app.home, "src"), side=1)
        buttons = [b for b in app.find_all("push button") if b.get_name() == "Find files"]
        assert len(buttons) == 2
        buttons[1].do_action(0)
        dialog = app.wait_for_dialog("Find Files")
        assert app.field_text(app.search_field(dialog, "Look in")) == os.path.join(app.home, "src")
        app.search("*.rs", dialog=dialog)
        assert _names(app, side=1) == ["..", "mod.rs"]
        assert app.row_cells("mod.rs", side=1)[1] == "app"
        assert "Folder" not in app.panel_columns(0)


@NEEDS_KEYBOARD
def test_a_folder_that_is_not_there_keeps_the_dialog_up():
    with App(**SEARCH_TREE) as app:
        dialog = app.open_search()
        app.type_into(app.search_field(dialog, "Look in"), os.path.join(app.home, "nowhere"))
        app.click("Find", root=dialog, depth=DIALOG_DEPTH)
        assert app.find("label", f"Not found: {os.path.join(app.home, 'nowhere')}", root=dialog, depth=DIALOG_DEPTH)
        assert "Find Files" in app.window_titles()


@NEEDS_KEYBOARD
def test_dot_dot_and_the_close_button_lead_back_to_the_folder():
    with App(**SEARCH_TREE) as app:
        app.search("*.txt")
        app.focus_row("..")
        app.press("Return")
        _wait_until(lambda: "src" in app.panel_files(0), f"the panel has {app.panel_files(0)}")
        assert "Folder" not in app.panel_columns(0)
        assert app.search_statuses() == []
        app.search("*.txt")
        app.click("Close the results")
        _wait_until(lambda: "src" in app.panel_files(0), f"the panel has {app.panel_files(0)}")
        assert app.search_statuses() == []


@NEEDS_KEYBOARD
def test_what_is_deleted_from_the_results_leaves_them():
    with App(**SEARCH_TREE) as app:
        app.search("*.txt")
        _pick(app, "note")
        app.press("F8")
        app.click("Delete", root=app.app_root())
        _wait_until(lambda: not app.exists("src", "app", "notes.txt"), "the file is still there")
        _wait_until(lambda: "notes.txt" not in app.panel_files(0), f"the panel has {app.panel_files(0)}")
        assert _names(app) == ["..", "old.txt", "top.txt"]
        assert "Folder" in app.panel_columns(0)


@NEEDS_KEYBOARD
@pytest.mark.skipif(os.geteuid() == 0, reason="root reads any folder")
def test_a_folder_not_read_on_a_refresh_keeps_its_rows_in_the_results():
    """Ctrl+R emptied the list of what was in a folder that could not be read just then."""
    with App(**SEARCH_TREE) as app:
        app.search("*.txt")
        found = _names(app)
        assert "notes.txt" in found
        folder = os.path.join(app.home, "src", "app")
        os.chmod(folder, 0)
        try:
            os.remove(os.path.join(app.home, "top.txt"))
            app.press("r", mods=["ctrl"])
            # What went elsewhere is seen to have gone, so the refresh is over.
            left = [name for name in found if name != "top.txt"]
            _wait_until(lambda: _names(app) == left, f"the panel has {_names(app)}")
            _wait_until(
                lambda: any("1 folder could not be read" in status for status in app.search_statuses()),
                f"nothing says a folder was not read: {app.search_statuses()}",
            )
        finally:
            os.chmod(folder, 0o755)
        os.remove(os.path.join(folder, "notes.txt"))
        app.press("r", mods=["ctrl"])
        left.remove("notes.txt")
        _wait_until(lambda: _names(app) == left, f"the panel has {_names(app)}")
        assert not any("could not be read" in status for status in app.search_statuses()), app.search_statuses()


@NEEDS_KEYBOARD
def test_the_results_may_be_left_while_they_are_read_again():
    """The thread that read them again was called off and let go of the panel where it stood,
    off the main thread: the application was gone with no word said."""
    with App(**SEARCH_TREE) as app:
        app.search("*.log; *.md", text="e")
        found = _names(app)
        assert "notes.md" in found
        # Not as it was, so it is read again: no file that ends in this test's time.
        with open(app.path("notes.md"), "w") as handle:
            handle.write("x" * 65536)
            handle.truncate(1 << 40)
        app.press("r", mods=["ctrl"])
        time.sleep(0.5)
        assert _names(app) == found, "the refresh was over before it was left"
        app.press("Left", mods=["alt"])
        _wait_until(lambda: app.search_statuses() == [], "the results were never left")
        time.sleep(1)
        assert app.proc.poll() is None, "the application is gone"
        assert "src" in app.panel_files(0)


@NEEDS_KEYBOARD
def test_nothing_is_copied_or_made_into_the_results():
    with App(**SEARCH_TREE) as app:
        app.search("*.txt")
        app.press("F7")
        assert app.find("label", "These are search results, not a folder") is not None
        assert "Create a new folder" not in app.window_titles()
        app.press("Tab")
        _pick(app, "z")
        app.press("F5")
        time.sleep(1)
        assert "Copy files" not in app.window_titles()


@NEEDS_KEYBOARD
def test_a_found_file_is_shown_in_its_folder_from_the_menu():
    with App(**SEARCH_TREE) as app:
        app.search("*.txt")
        _pick(app, "note")
        app.open_context_menu()
        app.click_menu_item("Show in its folder")
        _wait_for_path(app, os.path.join(app.home, "src", "app"))
        _wait_until(lambda: app.focused_row() == "notes.txt", f"the cursor is on {app.focused_row()}")
        assert app.search_statuses() == []


@NEEDS_KEYBOARD
def test_back_from_a_found_folder_brings_the_results_back_as_they_were():
    """The results are a step of the history: Alt+← shows them again, without searching,
    the cursor on the folder just left; once more, the folder the search began in."""
    with App(**SEARCH_TREE) as app:
        app.search("ap")
        assert _names(app) == ["..", "app"]
        app.focus_row("app")
        app.press("Return")
        _wait_for_path(app, os.path.join(app.home, "src", "app"))
        assert app.search_statuses() == []
        app.press("Left", mods=["alt"])
        _wait_until(lambda: app.search_statuses() != [], "the results never came back")
        assert _names(app) == ["..", "app"]
        _wait_until(lambda: app.focused_row() == "app", f"the cursor is on {app.focused_row()}")
        app.press("Left", mods=["alt"])
        _wait_until(lambda: "src" in app.panel_files(0), f"the panel has {app.panel_files(0)}")
        assert app.search_statuses() == []
        app.press("Right", mods=["alt"])
        _wait_until(lambda: app.search_statuses() != [], "forward never led to the results")
        assert _names(app) == ["..", "app"]


@NEEDS_KEYBOARD
def test_the_dialog_offers_the_searches_asked_for_lately():
    """It opens with the last one, and its menu puts an earlier one back into the fields."""
    with App(**SEARCH_TREE) as app:
        app.search("*.txt")
        app.search("", text="needle")
        dialog = app.open_search()
        assert app.field_text(app.search_field(dialog, "Text inside")) == "needle"
        past = app.find("toggle button", "Past searches", root=dialog, depth=DIALOG_DEPTH)
        past.do_action(0)
        app.click("*.txt", root=app.app_root(), depth=MENU_DEPTH)
        _wait_until(
            lambda: app.field_text(app.search_field(dialog, "Name")) == "*.txt",
            "the past search never came back into the fields",
        )
        assert app.field_text(app.search_field(dialog, "Text inside")) == ""
        app.click("Find", root=dialog, depth=DIALOG_DEPTH)
        app.wait_for_dialog_closed("Find Files")
        _wait_until(
            lambda: _names(app) == ["..", "notes.txt", "old.txt", "top.txt"],
            f"the panel has {_names(app)}",
        )


@NEEDS_KEYBOARD
def test_the_results_line_stands_in_the_place_of_the_path():
    """Ctrl+L brings the path forward over it, Escape puts it back, and Enter on the path
    goes to the folder the search began in."""
    with App(**SEARCH_TREE) as app:
        app.search("*.txt")
        with pytest.raises(AssertionError):
            app.path_entry(0)
        assert app.panel_path(1) == app.home
        app.press("l", mods=["ctrl"])
        _wait_until(lambda: _shows_path(app, 0), "Ctrl+L brought no path forward")
        assert app.panel_path(0) == app.home
        app.press("Escape")
        _wait_until(lambda: not _shows_path(app, 0), "Escape left the path in front")
        assert app.search_statuses() != []
        app.press("l", mods=["ctrl"])
        _wait_until(lambda: _shows_path(app, 0), "Ctrl+L brought no path forward")
        app.press("Return")
        _wait_until(lambda: app.search_statuses() == [], "the results stayed")
        _wait_until(lambda: "src" in app.panel_files(0), f"the panel has {app.panel_files(0)}")
        assert app.panel_path(0) == app.home


def _shows_path(app, side):
    try:
        app.path_entry(side)
        return True
    except AssertionError:
        return False


# --- acting as the administrator -------------------------------------------------------
#
# Only what can be seen without the password: pressing the lock — or the offer in a toast,
# or a menu item that leads there — mounts `admin:///`, and pkexec then asks the developer's
# own desktop, `dbus-run-session` or not. Going there is checked by hand.

NEEDS_ADMIN = pytest.mark.skipif(
    not ADMIN_INSTALLED,
    reason="gvfs's admin backend (gvfs-backends) is not installed: no lock button",
)
ADMIN_OPEN = "Open as the administrator"
ADMIN_EDIT = "Edit as the administrator"


def _has_state(node, state):
    """Whether an AT-SPI node reports `state` — `"SENSITIVE"`; `"CHECKED"` of a check box or a
    switch, `"PRESSED"` of a toggle button that is down, which is never CHECKED."""
    import gi

    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi

    return node.get_state_set().contains(getattr(Atspi.StateType, state))


@NEEDS_ADMIN
def test_each_panel_has_a_lock_for_this_computers_folders():
    with App() as app:
        buttons = app.admin_buttons()
        assert len(buttons) == 2
        for button in buttons:
            assert not _has_state(button, "PRESSED"), "the panel is the user's"
            assert _has_state(button, "SENSITIVE")


@NEEDS_ADMIN
@NEEDS_GVFS
def test_the_lock_is_greyed_on_a_server(app_on_a_share):
    app = app_on_a_share
    _open_the_share(app)
    left, right = app.admin_buttons()
    assert not _has_state(left, "SENSITIVE"), "a server has no administrator's place"
    assert _has_state(right, "SENSITIVE")


@NEEDS_ADMIN
@NEEDS_KEYBOARD
def test_one_folder_or_one_file_is_offered_to_the_administrator():
    with App(files=["notes.txt", "other.txt"], dirs=["docs"]) as app:
        _pick(app, "d")
        app.open_context_menu()
        items = [text for text, *_ in app.menu_items()]
        assert ADMIN_OPEN in items and ADMIN_EDIT not in items, items
        app.press("Escape")

        _pick(app, "n")
        app.open_context_menu()
        items = [text for text, *_ in app.menu_items()]
        assert ADMIN_EDIT in items and ADMIN_OPEN not in items, items
        app.press("Escape")

        # Two at once are not: an editor or a folder takes one.
        app.press("a", mods=["ctrl"])
        app.open_context_menu()
        items = [text for text, *_ in app.menu_items()]
        assert ADMIN_EDIT not in items and ADMIN_OPEN not in items, items


@NEEDS_ADMIN
@NEEDS_KEYBOARD
def test_a_folder_the_user_may_not_open_is_offered_to_the_administrator():
    with App(dirs=["locked"], modes={"locked": 0o000}) as app:
        app.go_to(os.path.join(app.home, "locked"))
        _wait_until(
            lambda: any(
                button.get_name() == ADMIN_OPEN
                for button in app.find_all("push button", depth=POPOVER_DEPTH)
            ),
            "the toast offered no way in",
        )
        assert any(
            label.get_name().startswith("Could not open the folder")
            for label in app.find_all("label", depth=POPOVER_DEPTH)
        )
        assert app.panel_path(0) == app.home, "the panel stays where it was"


# --- the wastebasket and the recent files ---------------------------------------
#
# The wastebasket is gvfsd-trash's, which under the wrappers looks at the run's own data
# folder, the application's too (NEEDS_TEST_TRASH); the recent files are GTK's list in it.
# The volumes dropdown cannot be driven over AT-SPI, so they are reached as an address
# typed into the path entry, which is what the dropdown's rows lead to.

WASTEBASKET = "trash:///"


def _delete_into_the_wastebasket(app, *names):
    """F8 on each of `names` in the left panel, confirmed."""
    for name in names:
        app.press("Home")
        app.focus_row(name)
        app.press("F8")
        app.click("Delete", root=app.app_root())
        _wait_until(lambda: not app.exists(name), f"{name} never went")


def _infos(app):
    folder = app.trash_infos()
    return sorted(os.listdir(folder)) if os.path.isdir(folder) else []


def _wait_for_trashed_rows(app, names):
    """The wastebasket's rows, in whatever order: newest first, and two deleted within
    one second have one time."""
    _wait_until(lambda: sorted(app.panel_files(0)) == sorted(names),
                f"the wastebasket shows {app.panel_files(0)}, not {names}")


def _wait_for_no_rows(app, side=0):
    """Waits for a panel to show no row at all: the wastebasket's top has no ".."."""
    import driver

    def empty():
        try:
            return app.panel_files(side, timeout=0.5) == []
        except driver.Timeout:
            return True

    _wait_until(empty, f"panel {side} still shows rows")


def _bar_says(app, text):
    _wait_until(lambda: app.find_all("label") and any(
        label.get_name() == text for label in app.find_all("label")
    ), f"the wastebasket's bar never said {text!r}")


@NEEDS_KEYBOARD
@NEEDS_TEST_TRASH
def test_what_goes_into_the_wastebasket_is_listed_there_by_its_name():
    with App(files=["alpha.txt"], dirs=["docs"]) as app:
        _delete_into_the_wastebasket(app, "alpha.txt")
        app.go_to(WASTEBASKET)
        _wait_for_files(app, ["alpha.txt"])
        assert app.panel_path(0) == WASTEBASKET
        assert app.volume_label(0) == "Wastebasket"
        _bar_says(app, "1 item in the wastebasket")
        # Where it came from, and the columns only the wastebasket has.
        headers = app.panel_columns(0)
        assert "Original location" in headers and "Deleted" in headers, headers
        assert app.row_cells("alpha.txt")[1] == app.home


@NEEDS_KEYBOARD
@NEEDS_TEST_TRASH
def test_restoring_puts_an_item_back_and_ctrl_z_takes_it_away_again():
    with App(files=["alpha.txt"], dirs=["docs"]) as app:
        _delete_into_the_wastebasket(app, "alpha.txt")
        app.go_to(WASTEBASKET)
        _wait_for_files(app, ["alpha.txt"])

        _open_menu_on(app, "alpha.txt")
        app.click_menu_item("Restore from the Wastebasket")
        _wait_until(lambda: app.exists("alpha.txt"), "the file never came back")
        assert _trashed(app) == [] and _infos(app) == []
        _bar_says(app, "The wastebasket is empty")
        assert app.find("label", "1 item restored from the wastebasket")

        _undo(app)
        _wait_until(lambda: not app.exists("alpha.txt"), "Ctrl+Z put nothing back into the wastebasket")
        assert _trashed(app) == ["alpha.txt"]


@NEEDS_KEYBOARD
@NEEDS_TEST_TRASH
def test_the_bars_button_restores_and_a_place_taken_is_said():
    with App(files=["alpha.txt", "beta.txt"]) as app:
        _delete_into_the_wastebasket(app, "alpha.txt", "beta.txt")
        with open(app.path("beta.txt"), "w") as fh:
            fh.write("another")
        app.go_to(WASTEBASKET)
        _wait_for_trashed_rows(app, ["alpha.txt", "beta.txt"])
        app.press("a", mods=["ctrl"])

        app.click("Restore")
        _wait_until(lambda: app.exists("alpha.txt"), "the marked file never came back")
        # After the toasts of the two deletions, which go first.
        assert app.find("label", 'Something called "beta.txt" is in its place already', timeout=20)
        assert _trashed(app) == ["beta.txt"], "the file whose place was taken left the wastebasket"
        with open(app.path("beta.txt")) as fh:
            assert fh.read() == "another"


def _plant_in_the_wastebasket(app, names):
    """Puts files named `names` into the test's wastebasket as F8 would have, deleted from
    the home a while ago — their `.trashinfo` first, then the file — and has gvfsd-trash
    look again, as the application does (trash::settle)."""
    os.makedirs(app.trash_infos(), exist_ok=True)
    os.makedirs(app.trash_files(), exist_ok=True)
    for name in names:
        with open(os.path.join(app.trash_infos(), name + ".trashinfo"), "w") as fh:
            fh.write("[Trash Info]\n"
                     f"Path={urllib.parse.quote(app.path(name))}\n"
                     "DeletionDate=2026-12-01T10:00:00\n")
        with open(os.path.join(app.trash_files(), name), "w") as fh:
            fh.write(name)
    subprocess.run(["gio", "list", "trash:///"], capture_output=True, timeout=30)


@NEEDS_KEYBOARD
@NEEDS_TEST_TRASH
def test_restoring_what_came_from_nowhere_known_says_so():
    """An item whose `.trashinfo` is damaged stands in the list, and "Restore" said it was
    not in the wastebasket any more."""
    with App() as app:
        _plant_in_the_wastebasket(app, ["alpha.txt"])
        with open(os.path.join(app.trash_infos(), "alpha.txt.trashinfo"), "w") as fh:
            fh.write("[Trash Info]\nDeletionDate=2026-12-01T10:00:00\n")
        app.go_to(WASTEBASKET)
        _wait_for_trashed_rows(app, ["alpha.txt"])
        app.focus_row("alpha.txt")
        app.click("Restore")
        said = '"alpha.txt" stays in the wastebasket: where it was before is not known'
        assert app.find("label", said, timeout=20)
        assert _trashed(app) == ["alpha.txt"]


@NEEDS_KEYBOARD
@NEEDS_TEST_TRASH
def test_restoring_is_an_operation_that_pauses_and_stops():
    """Restore from the wastebasket in the operations' list, as a permanent deletion goes:
    counted by the item while it goes, held by "Pause", stopped by "Cancel" — what it did
    not reach stays in the wastebasket, and a toast says how far it got.

    It read the whole wastebasket again for every item it put back, twice, with nothing on
    screen and no way to stop it: thousands of items took tens of minutes.
    """
    names = [f"f{number:02}.txt" for number in range(60)]
    # Half a minute of it, of which the test waits for a few seconds: at ten a second it was
    # over in six, before a slow CI machine had got as far as the pause.
    with App(entry_pace=2) as app:
        _plant_in_the_wastebasket(app, names)
        app.go_to(WASTEBASKET)
        _wait_until(lambda: any(name in app.panel_files(0) for name in names),
                    "the planted items are not in the wastebasket")
        app.press("a", mods=["ctrl"])
        app.click("Restore")

        buttons = app.open_operations()
        assert "Cancel the operation: Restoring 60 items" in buttons, buttons
        assert not any(name.startswith("Details:") for name in buttons), buttons
        _wait_until(
            lambda: any(text.startswith("Restored ") and " of 60" in text
                        for text in _labels_in_the_list(app)),
            "the list does not count what is restored",
        )

        def back():
            return sum(app.exists(name) for name in names)

        app.click_operation("Pause", "Restoring 60 items")
        time.sleep(0.5)
        held = back()
        time.sleep(1.5)
        assert held < 60, "the restore was over before the pause"
        assert back() == held, "the restore went on through the pause"

        app.click_operation("Cancel the operation", "Restoring 60 items")
        app.wait_for_operations_done()
        restored = back()
        assert 0 < restored < 60, f"{restored} of the 60 came back"
        assert len(_trashed(app)) == 60 - restored, "what was not reached left the wastebasket"
        _wait_until(
            lambda: any(text.startswith("Restoring stopped: ")
                        for text in _labels_in_the_list(app)),
            "no toast said how far the restore got",
        )


@NEEDS_KEYBOARD
@NEEDS_TEST_TRASH
def test_a_sticks_trash_copied_elsewhere_is_a_folder_like_any_other():
    """A copy of a stick, made with its trash in it, is a folder: its `.Trash-$uid/files`
    shows what is in it, not the wastebasket, and F8 there puts a file into the wastebasket
    as anywhere. A disk's trash is at the top of a mounted filesystem, nowhere else.

    Told by its shape alone, the copy showed the real wastebasket in its place, "Empty the
    Wastebasket…" and all, and its own files could be neither changed nor put back.
    """
    trash = os.path.join("backup", "stick", f".Trash-{os.getuid()}")
    files = {
        os.path.join(trash, "files", "a.txt"): "a",
        os.path.join(trash, "info", "a.txt.trashinfo"):
            "[Trash Info]\nPath=a.txt\nDeletionDate=2026-12-01T10:00:00\n",
    }
    with App(files=files) as app:
        folder = app.path(trash, "files")
        app.go_to(folder)
        _wait_until(lambda: "a.txt" in app.panel_files(0), "the folder's own file is not shown")
        assert app.panel_path(0) == folder, f"the panel went to {app.panel_path(0)}"

        app.focus_row("a.txt")
        app.press("F8")
        app.click("Delete", root=app.app_root())
        _wait_until(lambda: not os.path.exists(os.path.join(folder, "a.txt")), "F8 put nothing away")
        _wait_until(lambda: _trashed(app) == ["a.txt"], "the file did not go into the wastebasket")


@NEEDS_KEYBOARD
@NEEDS_TEST_TRASH
def test_deleting_from_the_wastebasket_is_for_good_and_waits_for_the_number():
    with App(files=["alpha.txt", "beta.txt"], settings=TYPED) as app:
        _delete_into_the_wastebasket(app, "alpha.txt", "beta.txt")
        app.go_to(WASTEBASKET)
        _wait_for_trashed_rows(app, ["alpha.txt", "beta.txt"])
        app.press("a", mods=["ctrl"])

        app.press("F8")
        dialog = app.wait_for_dialog("Delete 2 items permanently?")
        assert app.find("label", "What is deleted from the wastebasket cannot be brought back.", root=dialog)
        field = app.find(
            "text", "To confirm, type how many items are deleted:", root=dialog, depth=DIALOG_DEPTH
        )
        app.type_into(field, "2")
        button = app.find("push button", "Delete permanently", root=dialog)
        _wait_until(lambda: _sensitive(button), "the number typed did not let the deletion go ahead")
        app.click("Delete permanently", root=dialog)

        _wait_until(lambda: _trashed(app) == [], "the wastebasket still holds them")
        assert _infos(app) == [], "what said where they came from stayed"
        _bar_says(app, "The wastebasket is empty")


@NEEDS_KEYBOARD
@NEEDS_TEST_TRASH
def test_emptying_the_wastebasket_asks_first():
    with App(files=["alpha.txt", "beta.txt"], dirs=["docs"]) as app:
        _delete_into_the_wastebasket(app, "alpha.txt", "beta.txt", "docs")
        app.go_to(WASTEBASKET)
        _wait_for_trashed_rows(app, ["docs", "alpha.txt", "beta.txt"])
        _bar_says(app, "3 items in the wastebasket")

        app.click("Empty the Wastebasket…")
        dialog = app.wait_for_dialog("Empty the wastebasket?")
        assert app.find(
            "label", "All 3 items will be deleted permanently, and they cannot be brought back.", root=dialog
        )
        app.click("Cancel", root=dialog)
        app.wait_for_dialog_closed("Empty the wastebasket?")
        assert len(_trashed(app)) == 3, "cancelled, and still emptied"

        app.click("Empty the Wastebasket…")
        dialog = app.wait_for_dialog("Empty the wastebasket?")
        app.click("Empty the Wastebasket", root=dialog)
        _wait_until(lambda: _trashed(app) == [] and _infos(app) == [], "the wastebasket was not emptied")
        _bar_says(app, "The wastebasket is empty")
        _wait_for_no_rows(app)


@NEEDS_KEYBOARD
@NEEDS_TEST_TRASH
def test_a_folder_in_the_wastebasket_is_looked_at_only():
    with App(files=["docs/inner.txt"]) as app:
        _delete_into_the_wastebasket(app, "docs")
        app.go_to(WASTEBASKET)
        _wait_for_files(app, ["docs"])
        app.focus_row("docs")
        app.press("Return")
        _wait_for_files(app, ["..", "inner.txt"])
        assert app.panel_path(0) == "trash:///docs"
        assert app.volume_label(0) == "Wastebasket"

        app.press("F7")
        assert app.find("label", "A folder cannot be created in the wastebasket")
        app.focus_row("inner.txt")
        app.press("F8")
        assert app.find(
            "label", "Nothing inside a folder in the wastebasket can be deleted; delete or restore the whole folder"
        )
        app.press("F5")
        assert app.find("label", "Files cannot be copied or moved out of the wastebasket; restore them first")
        assert os.path.exists(os.path.join(app.trash_files(), "docs", "inner.txt"))

        # ".." leads to the wastebasket, not to the trash's own folder.
        app.press("Home")
        app.press("Return")
        _wait_for_files(app, ["docs"])
        assert app.panel_path(0) == WASTEBASKET


@NEEDS_KEYBOARD
@NEEDS_TEST_TRASH
def test_nothing_is_copied_into_the_wastebasket(app):
    app.press("Tab")
    app.go_to(WASTEBASKET)
    _wait_until(lambda: app.volume_label(1) == "Wastebasket", "the right panel never went to the wastebasket")
    _wait_for_no_rows(app, side=1)
    app.press("Tab")
    app.focus_row("alpha.txt")
    app.press("F5")
    assert app.find("label", "Files cannot be copied or moved into the wastebasket; delete them with F8")
    assert _trashed(app) == []


@NEEDS_KEYBOARD
@NEEDS_TEST_TRASH
def test_the_recent_files_come_newest_first_and_only_those_still_there():
    """A file of this machine's disks that has gone is left out; one in a far place — the
    runtime directory, as a FUSE mount — is shown as GTK's list has it, never asked after:
    a FUSE mount held the reading there for good."""
    far = os.path.join(os.environ.get("XDG_RUNTIME_DIR", "/run/user/%d" % os.getuid()), "far.txt")
    with App(files=["old.txt", "new.txt"], recent=["new.txt", "gone.txt", far, "old.txt"]) as app:
        # From the wastebasket: its bar goes with it.
        app.go_to(WASTEBASKET)
        _bar_says(app, "The wastebasket is empty")
        app.go_to("recent:///")
        _wait_for_files(app, ["..", "new.txt", "far.txt", "old.txt"])
        assert app.volume_label(0) == "Recent"
        assert not any(label.get_name() == "The wastebasket is empty" for label in app.find_all("label"))
        headers = app.panel_columns(0)
        assert "Folder" in headers and "Last opened" in headers, headers

        # ".." leads back where the panel was.
        app.press("Home")
        app.press("Return")
        _wait_for_path(app, WASTEBASKET)


@NEEDS_KEYBOARD
def test_the_recent_files_are_files_and_not_those_kept_private():
    """As gvfs's `recent:///` has them, which is what Nautilus shows: a folder is left out —
    written down as one, or as anything else — and so is an entry its application marked
    private."""
    recent = [
        "shown.txt",
        ("docs", {"mime": "inode/directory"}),
        "papers",
        ("secret.txt", {"private": True}),
    ]
    with App(files=["shown.txt", "secret.txt"], dirs=["docs", "papers"], recent=recent) as app:
        app.go_to("recent:///")
        _wait_for_files(app, ["..", "shown.txt"])


@NEEDS_KEYBOARD
def test_a_file_looked_at_with_f3_comes_up_in_the_recent_files():
    """F3 puts the file on the list, as opening it does — on top, though it was there
    already: an entry opened again changes its date of change, not its date of visit, and
    the list goes by the first."""
    with App(files=["old.txt", "new.txt"], recent=["new.txt", "old.txt"]) as app:
        app.press("Tab")
        app.go_to("recent:///")
        _wait_for_files(app, ["..", "new.txt", "old.txt"], side=1)
        app.press("Tab")
        app.focus_row("old.txt")
        app.press("F3")
        _wait_until(
            lambda: any(title.startswith("View") for title in app.window_titles()),
            "F3 opened no viewer",
        )
        _wait_for_files(app, ["..", "old.txt", "new.txt"], side=1)


@NEEDS_KEYBOARD
def test_a_recent_file_is_taken_off_the_list_and_stays_where_it_is():
    with App(files=["old.txt", "new.txt"], recent=["new.txt", "old.txt"]) as app:
        app.go_to("recent:///")
        _wait_for_files(app, ["..", "new.txt", "old.txt"])
        _open_menu_on(app, "old.txt")
        app.click_menu_item("Remove from Recent")
        _wait_for_files(app, ["..", "new.txt"])
        assert app.exists("old.txt")


@NEEDS_KEYBOARD
def test_a_file_opened_here_joins_the_recent_files():
    with App(files=["a.txt"], apps=FAKE_VIEWER) as app:
        app.focus_row("a.txt")
        app.press("Return")
        assert app.wait_for_opened("fake") == [app.path("a.txt")]
        app.go_to("recent:///")
        _wait_for_files(app, ["..", "a.txt"])


# --- a server that has stopped answering --------------------------------------
#
# The share's daemon is stopped with a signal: it takes every request and answers none, as a
# server does whose network has gone, and the window and the operations have to do without.


def _daemons(name):
    """The daemons of that name in this run's session, told by their runtime directory: those
    of a run beside this one, or of the desktop, are nobody's to stop."""
    ours = f"XDG_RUNTIME_DIR={os.environ['XDG_RUNTIME_DIR']}".encode()
    found = []
    for pid in filter(str.isdigit, os.listdir("/proc")):
        try:
            with open(f"/proc/{pid}/comm") as comm, open(f"/proc/{pid}/environ", "rb") as environ:
                # The kernel keeps 15 letters of a name.
                if comm.read().strip() == name[:15] and ours in environ.read().split(b"\0"):
                    found.append(int(pid))
        except OSError:
            continue
    return found


@contextlib.contextmanager
def _silent(name):
    daemons = _daemons(name)
    assert daemons, f"no {name} runs"
    for pid in daemons:
        os.kill(pid, signal.SIGSTOP)
    try:
        yield
    finally:
        for pid in daemons:
            os.kill(pid, signal.SIGCONT)


def _share_silent():
    return _silent("gvfsd-localtest")


def _call_off(app, saying):
    """Presses "Cancel" on the toast that says `saying`, and waits until the toast has gone: a
    button pressed over AT-SPI is clicked a quarter of a second later, and a share that goes on
    before that answers what was not called off yet."""
    assert app.find("label", saying), f"no toast says {saying!r}"
    app.click("Cancel")
    _wait_until(
        lambda: not any(label.get_name() == saying for label in app.find_all("label")),
        f"{saying!r} was not called off",
    )


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_a_share_that_stopped_answering_does_not_freeze_the_window(tmp_path):
    """F5's dialog comes up on a file of it, and F9 can be called off: both asked the share on
    the main thread, and the window stood still until it answered."""
    script, ran_in = _fake_terminal(tmp_path)
    with App(
        files=["subdir/alpha.txt"],
        settings={"recent-servers": f"['{SHARE}']", "terminal": f"'{script}'"},
    ) as app:
        _share_subdir_on_the_left(app, then_switch=False)
        app.focus_row("alpha.txt")
        with _share_silent():
            app.press("F5")
            dialog = app.wait_for_dialog("Copy files")
            assert app.find("label", 'Copy the file "alpha.txt" to:', root=dialog)
            app.click("Cancel", root=dialog)
            app.wait_for_dialog_closed("Copy files")

            app.press("F9")
            _call_off(app, "Opening the terminal...")
        time.sleep(1)
        assert not ran_in.exists(), "the terminal was called off and came up"

        app.press("F9")
        _wait_until(ran_in.exists, "the terminal never ran")
        assert ran_in.read_text().strip().endswith("/subdir")


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_a_folder_that_will_not_open_leads_back_past_one_not_read_yet():
    """The panel stands in a folder before it has read it. From one a silent server still owes,
    a second folder is opened, in the rows that are still the first one's, and will not open: the
    panel went back to the server, its address over the files of the home."""
    with App(
        files=["alpha.txt"],
        dirs=["locked"],
        modes={"locked": 0o000},
        settings={"recent-servers": f"['{SHARE}']"},
    ) as app:
        _open_the_share(app)
        app.go_to(app.home)
        app.wait_for_file_in_panel("alpha.txt")
        with _share_silent():
            app.press("Left", mods=["alt"])
            _wait_until(lambda: app.panel_path(0).startswith("localtest://"), "Alt+Left did nothing")
            app.focus_row("locked")
            app.press("Return")
            _wait_for_path(app, app.home)
            assert "alpha.txt" in app.panel_files(0)


@contextlib.contextmanager
def _one_processor():
    """What is started inside has one processor to run on, and so one thread for what it does by
    the way."""
    all_of_them = os.sched_getaffinity(0)
    os.sched_setaffinity(0, {min(all_of_them)})
    try:
        yield
    finally:
        os.sched_setaffinity(0, all_of_them)


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_a_window_closed_on_a_silent_share_takes_nothing_from_the_other_one():
    """The folder a window was still reading when it closed was never given up, and held the one
    thread there is with one processor: in the other window no folder was read any more."""
    with _one_processor():
        started = App(files=["subdir/inside.txt"], settings={"recent-servers": f"['{SHARE}']"})
    with started as app:
        _open_the_share(app)
        app.go_to(app.home)
        app.wait_for_file_in_panel("subdir")
        with _share_silent():
            app.press("Left", mods=["alt"])
            _wait_until(lambda: "listing" in app.threads(), f"nothing reads the share: {app.threads()}")
            # What a typed path is, the share is asked too, and that question holds the panel: it
            # is not the panel's going that calls the reading off, but the window's closing.
            app.go_to(f"{SHARE}/{os.path.basename(app.home)}/subdir")
            app.open_another_window()
            windows = app.app_root().get_child_count()
            app.click("Close", root=app.main_window())
            # From here on the other window is the first there is.
            _wait_until(lambda: app.app_root().get_child_count() < windows, "the window never closed")
            app.enter("subdir")
            _wait_for_files(app, ["..", "inside.txt"])
            _wait_until(lambda: "listing" not in app.threads(), "the closed window reads on")


def _has_no_rows(app, side=0):
    """Not even "..": the panel's first folder has not been read yet."""
    with pytest.raises(Timeout):
        app.panel_files(side, timeout=0.5)


@NEEDS_KEYBOARD
def test_a_home_on_a_server_holds_up_no_window():
    """The first folder was read before there was a window: with the home on a server that had
    gone silent none ever came up. Its rows come after the window, and the keyboard is on the
    first of them, as it is with a home of this machine's."""
    with App(files=["alpha.txt", "beta.txt"], silent_home=True) as app:
        _has_no_rows(app)
        app.home_answers()
        for side in (0, 1):
            _wait_for_files(app, ["..", "alpha.txt", "beta.txt"], side)
        _wait_until(lambda: app.focused_row() == "..", "the keyboard is not in the list")
        app.press("Down")
        _wait_until(lambda: app.focused_row() == "alpha.txt", "the arrows do not move the cursor")


@NEEDS_KEYBOARD
def test_a_home_never_read_is_read_when_the_panel_comes_back_to_it():
    """Going elsewhere calls the first reading off. The folder would not open, and the panel is
    back in the home, with no rows of its own to show again. Nor does the home open at first:
    ".." is there all the same, to leave it by."""
    with tempfile.TemporaryDirectory() as elsewhere, App(files=["alpha.txt"], silent_home=True) as app:
        locked = os.path.join(elsewhere, "locked")
        os.mkdir(locked, 0o000)
        app.go_to(locked)
        _wait_for_path(app, app.home)
        _has_no_rows(app)
        # The rows take the keyboard from no one: the line being typed is gone on with.
        app.press("l", mods=["ctrl"])
        app.type_into(app.path_entry(0), elsewhere)
        os.chmod(app.home, 0o000)
        app.home_answers()
        _wait_for_files(app, [".."])
        app.press("Return")
        _wait_for_files(app, ["..", "locked"])
        os.chmod(app.home, 0o700)
        app.press("Left", mods=["alt"])
        _wait_for_files(app, ["..", "alpha.txt"])


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_a_quick_drop_onto_a_silent_share_does_not_freeze_the_window():
    """Let go before the share has said whether the files are there already: the drop asked it
    then and there, on the main thread."""
    with App(
        files=["alpha.txt", "beta.txt", "gamma.txt", "subdir/inside.txt"],
        settings={"recent-servers": f"['{SHARE}']"},
    ) as app:
        geometry = app.row_geometry("alpha.txt", "gamma.txt")
        _share_subdir_on_the_left(app)
        with _share_silent():
            app.drag(app.row_point(geometry, "alpha.txt", side=1), app.empty_point(geometry, side=0))
            _call_off(app, "Checking what is in the target folder already...")
        time.sleep(1)
        assert not app.exists("subdir", "alpha.txt"), "the copy was called off and was made"


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_a_search_on_a_silent_share_is_stopped():
    """Escape ends the search whatever the share does: it was in the middle of reading a file,
    and what it had to say at its end was asked of the share on the main thread."""
    with App(files={"subdir/long.txt": "x" * 65536}, settings={"recent-servers": f"['{SHARE}']"}) as app:
        # Not a text the search passes over at its first zeros, and long enough to be read still.
        with open(app.path("subdir", "long.txt"), "r+b") as handle:
            handle.truncate(1 << 40)
        _share_subdir_on_the_left(app, then_switch=False)
        dialog = app.open_search()
        app.type_into(app.search_field(dialog, "Text inside"), "needle")
        app.click("Find", root=dialog, depth=DIALOG_DEPTH)
        app.wait_for_dialog_closed("Find Files")
        _wait_until(app.search_statuses, "the search never began")
        with _share_silent():
            time.sleep(0.5)
            assert SEARCH_RUNNING in app.search_statuses()[0], "the search was over before the share was"
            app.press("Escape")
            assert app.wait_for_search().endswith(" · stopped")


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_a_copy_from_a_silent_share_is_cancelled_and_lets_the_next_one_go():
    """The copy waits for the share in the middle of a file. "Cancel" did nothing to it, and
    the disks it held kept the copy after it waiting for good."""
    with App(
        files={"alpha.txt": "alpha", "gamma.log": "", "subdir/inside.txt": ""},
        copy_limit=COPY_LIMIT,
        settings={"recent-servers": f"['{SHARE}']"},
    ) as app:
        with open(app.path("gamma.log"), "wb") as handle:
            handle.truncate(BIG)
        _right_panel_into_subdir(app)
        _open_the_share(app)
        _into_the_home_on_the_share(app)
        _wait_until(lambda: "gamma.log" in app.panel_files(0), "the share does not show the file")
        app.focus_row("gamma.log")
        app.press("F5")
        app.click("Copy", root=app.wait_for_dialog("Copy files"))
        app.wait_for_dialog_closed("Copy files")
        _wait_until(lambda: app.exists("subdir", "gamma.log"), "the copy never began")

        # The next one has nothing to do with the share, but for the disk they both write to.
        app.go_to(app.home)
        _wait_for_path(app, app.home, side=0)
        app.focus_row("alpha.txt")
        app.press("F5")
        app.click("Copy", root=app.wait_for_dialog("Copy files"))
        app.open_operations()
        _wait_until(
            lambda: 'Start now: Copying "alpha.txt"' in app.operation_buttons(),
            f"the second copy is not waiting: {app.operation_buttons()}",
        )
        with _share_silent():
            time.sleep(0.5)
            app.click_operation("Cancel the operation", GAMMA_COPY)
            _wait_until(lambda: app.exists("subdir", "alpha.txt"), "the next copy waits still", timeout=15)
            app.wait_for_operations_done()
            assert sorted(os.listdir(app.path("subdir"))) == ["alpha.txt", "inside.txt"]


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_a_move_from_a_silent_share_is_cancelled_and_leaves_the_original():
    """A move to another disk is a copy and then a deletion, and waits for the share as the copy
    does. Cancelled, it has the original where it was, whole, and nothing of it in the folder
    it was going to."""
    with App(
        files={"gamma.log": "", "subdir/inside.txt": ""},
        copy_limit=COPY_LIMIT,
        settings={"recent-servers": f"['{SHARE}']"},
    ) as app:
        with open(app.path("gamma.log"), "wb") as handle:
            handle.truncate(BIG)
        _right_panel_into_subdir(app)
        _open_the_share(app)
        _into_the_home_on_the_share(app)
        _wait_until(lambda: "gamma.log" in app.panel_files(0), "the share does not show the file")
        app.focus_row("gamma.log")
        app.press("F6")
        _confirm_move(app)
        _wait_until(lambda: app.exists("subdir", "gamma.log"), "the move never began")
        with _share_silent():
            time.sleep(0.5)
            app.click_operation("Cancel the operation", GAMMA_MOVE)
            app.wait_for_operations_done()
            assert os.listdir(app.path("subdir")) == ["inside.txt"]
        assert os.path.getsize(app.path("gamma.log")) == BIG


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_undoing_on_a_silent_share_is_called_off_and_another_undo_goes_on():
    """Ctrl+Z of a rename on the share waits for it, and says so. Called off, it leaves the
    rename to be undone yet, and lets any other operation be undone: every undo after it was
    refused, "Another undo is still running"."""
    with App(
        files={"beta.txt": "", "subdir/alpha.txt": "alpha"},
        settings={"recent-servers": f"['{SHARE}']"},
    ) as app:
        _rename(app, "beta.txt", "beta2.txt")
        app.wait_for_dialog_closed("Rename the file")
        _share_subdir_on_the_left(app, then_switch=False)
        app.focus_row("alpha.txt")
        app.press("F2")
        dialog = app.wait_for_dialog("Rename the file")
        app.type_into(app.find("text", root=dialog), "alpha2.txt")
        app.click("Rename", root=dialog)
        app.wait_for_dialog_closed("Rename the file")
        _wait_until(lambda: "alpha2.txt" in app.panel_files(0), "the share does not show the new name")

        with _share_silent():
            app.press("z", mods=["ctrl"])
            app.click_operation("Cancel the operation", 'Renaming "alpha2.txt" back to "alpha.txt"')
            app.wait_for_operations_done()
            window = _open_history(app)
            app.click(
                'Undo: "beta.txt" renamed to "beta2.txt"', root=window, depth=POPOVER_DEPTH
            )
            app.wait_for_dialog_closed("History")
            _wait_until(lambda: app.exists("beta.txt"), "the other rename was not undone")
            assert app.exists("subdir", "alpha2.txt")

        app.press("z", mods=["ctrl"])
        _wait_until(lambda: app.exists("subdir", "alpha.txt"), "the rename can be undone no more")


# What mounts an archive or a share is gvfsd: stopped, it takes the request and mounts nothing
# yet, as with an archive of many gigabytes or a server far away.


def _archives_mounted():
    return [name for name in os.listdir(gvfs_dir()) if name.startswith("archive:")]


@NEEDS_KEYBOARD
@NEEDS_ARCHIVES
def test_an_archive_slow_to_open_does_not_pull_the_panel_back():
    """The user has gone elsewhere by the time it is open: the panel stays there. It said
    nothing of the wait either, and Enter looked ignored."""
    with App(
        files=["subdir/b.txt"],
        archives={"backup.zip": {"top.txt": "x"}, "slow.zip": {"inner.txt": "x"}},
    ) as app:
        _enter_the_archive(app)
        app.enter("..")
        app.wait_for_file_in_panel("slow.zip")
        before = len(_archives_mounted())
        with _silent("gvfsd"):
            app.focus_row("slow.zip")
            app.press("Return")
            _wait_until(lambda: app.busy_spinners() != [], "nothing says the archive is being opened")
            # Again: it waits for the same opening.
            app.press("Return")
            _wait_until(lambda: app.busy_spinners() != [], "the second Enter ended the wait")
            app.focus_row("subdir")
            app.press("Return")
            _wait_for_files(app, ["..", "b.txt"])
            assert not app.busy_spinners(), "the folder is read, and the spinner goes on"
        _wait_until(lambda: len(_archives_mounted()) > before, "the archive was never mounted")
        time.sleep(1)
        assert app.panel_files(0) == ["..", "b.txt"], "the archive pulled the panel away"

        # Waited for, it is walked into.
        app.enter("..")
        app.wait_for_file_in_panel("slow.zip")
        app.focus_row("slow.zip")
        app.press("Return")
        app.wait_for_file_in_panel("inner.txt")


@NEEDS_GVFS
@NEEDS_KEYBOARD
def test_a_slow_server_leaves_the_keyboard_to_the_other_panel():
    """The panel goes to the server it was sent to; the keys stay where the user works now."""
    with App(files=["alpha.txt", "beta.txt"], settings={"recent-servers": f"['{SHARE}']"}) as app:
        _open_the_share(app)
        app.go_to(app.home)
        app.wait_for_file_in_panel("alpha.txt")
        with _silent("gvfsd"):
            app.open_network_menu(0)
            app.click_network_item(SHARE)
            # Tab pressed while the menu is still closing is the menu's, on GTK 4.14.
            _wait_until(lambda: not app.network_menu_items(), "the network menu stayed open")
            _wait_until(lambda: app.busy_spinners() != [], "nothing says the server is being reached")
            app.press("Tab")
            app.focus_row("beta.txt")
            assert app.panel_path(0) == app.home
        _wait_until(
            lambda: app.panel_path(0).startswith("localtest://"), "the panel never reached the share", timeout=20
        )
        time.sleep(0.5)
        assert app.focused_row() == "beta.txt", f"the keyboard went to {app.focused_row()!r}"
