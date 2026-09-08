"""Драйвер GUI-тестов grustyfm через AT-SPI.

Приложение запускается с изолированным HOME, поэтому обе панели открываются
в подготовленном каталоге и стартовое состояние детерминировано.

Полный набор, вместе с клавиатурными сценариями::

    env -u WAYLAND_DISPLAY GRUSTYFM_GUI_KEYBOARD=1 xvfb-run -a \\
      dbus-run-session -- bash -c 'openbox --sm-disable & sleep 2; pytest tests/gui/ -v'

Быстрый прогон на живой сессии (клавиатурные тесты пропустятся сами)::

    pytest tests/gui/ -v

Почему обёртка именно такая — всё проверено экспериментом, не выведено из документации:

* ``GDK_BACKEND=x11`` (ставит сам драйвер) обязателен. Со снятым ``WAYLAND_DISPLAY``
  GTK всё равно находит сокет ``wayland-0`` в ``XDG_RUNTIME_DIR`` и подключается
  к настоящему композитору — окно уходит на реальный экран мимо Xvfb.
* ``dbus-run-session`` нужен, потому что AT-SPI-реестр инжектит клавиши через XTEST
  на своём дисплее. Реестр из основной сессии сидит на :0 и до Xvfb не дотянется.
* Оконный менеджер нужен: без него GTK не считает окно активным, ни один виджет
  не держит фокус и стрелки никуда не приходят. При этом если WM есть, самим
  трогать X-фокус нельзя — попадёшь в рамку, которую подставил WM, и отнимешь
  фокус у приложения (см. :meth:`App._ensure_x_focus`).
* Headless не работает вовсе: под ``GDK_BACKEND=broadway`` GTK4 не создаёт
  AT-SPI-контекст (только для X11/Wayland) и приложение невидимо для драйвера.

Выделение файлов: список (``ColumnView``, роль ``tree table``) не выставляет
интерфейс ``Selection``, интерфейсов ``Table``/``TableCell`` в GTK 4.14 нет совсем,
а у строк единственное действие ``listitem.scroll-to``. У Nautilus так же — это
пробел GTK4, а не дефект приложения. Поэтому выделяем клавишами:
:meth:`App.select_current_row` (``Shift+Down``), а положение курсора читаем через
:meth:`App.focused_row` по состоянию ``FOCUSED``.
"""

import os
import shutil
import signal
import subprocess
import tempfile
import time

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi  # noqa: E402

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
BINARY = os.path.join(REPO_ROOT, "target", "debug", "grustyfm")

# Свежая сессия D-Bus поднимает gvfs и порталы с нуля — это занимает ~30 с
STARTUP_TIMEOUT = 90.0
# Диалоги и обновление панелей происходят асинхронно
ACTION_TIMEOUT = 5.0
POLL_INTERVAL = 0.1

# Keysym'ы X11 для press(). F7 = 0xFFC4 подтверждён экспериментально.
KEY = {
    "F1": 0xFFBE, "F2": 0xFFBF, "F3": 0xFFC0, "F4": 0xFFC1,
    "F5": 0xFFC2, "F6": 0xFFC3, "F7": 0xFFC4, "F8": 0xFFC5,
    "Tab": 0xFF09, "Return": 0xFF0D, "Escape": 0xFF1B,
    "Up": 0xFF52, "Down": 0xFF54, "Left": 0xFF51, "Right": 0xFF53,
    "space": 0x0020, "Insert": 0xFF63, "Delete": 0xFFFF,
    "a": 0x0061, "h": 0x0068,
}

MODIFIER = {"ctrl": 0xFFE3, "shift": 0xFFE1, "alt": 0xFFE9}

_atspi_ready = False


def _ensure_atspi():
    global _atspi_ready
    if not _atspi_ready:
        Atspi.init()
        _atspi_ready = True


def _deadline(timeout):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        yield
        time.sleep(POLL_INTERVAL)


class Timeout(AssertionError):
    """Ожидаемое состояние UI не наступило за отведённое время."""


def _has_window_manager():
    """Есть ли на текущем дисплее оконный менеджер."""
    try:
        from Xlib import X, display as xdisplay

        disp = xdisplay.Display()
        atom = disp.intern_atom("_NET_SUPPORTING_WM_CHECK")
        return disp.screen().root.get_full_property(atom, X.AnyPropertyType) is not None
    except Exception:
        return False


def keyboard_supported():
    """Можно ли посылать клавиши в приложение.

    XTEST доставляет события окну с X-фокусом, поэтому на живой сессии клавиши
    ушли бы в окно пользователя. Отбирать у него фокус тесты не должны, так что
    клавиатурные сценарии включаются явно — переменной ``GRUSTYFM_GUI_KEYBOARD=1``,
    которую выставляет документированная обёртка с Xvfb.

    Если переменной нет, включаем клавиатуру только на дисплее без WM: там
    владельца фокуса всё равно нет и отбирать не у кого.
    """
    forced = os.environ.get("GRUSTYFM_GUI_KEYBOARD")
    if forced is not None:
        return forced == "1"
    return not _has_window_manager()


class App:
    """Запущенный экземпляр grustyfm, управляемый через AT-SPI.

    Используется как контекстный менеджер — процесс гарантированно завершается,
    даже если тест упал.
    """

    def __init__(self, files=(), dirs=(), links=None):
        """links — {имя: цель}; цель может не существовать (битая ссылка)."""
        _ensure_atspi()
        self.home = tempfile.mkdtemp(prefix="grustyfm-test-")
        for name in dirs:
            os.makedirs(os.path.join(self.home, name), exist_ok=True)
        for name in files:
            path = os.path.join(self.home, name)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w") as fh:
                fh.write(name)
        for name, target in (links or {}).items():
            os.symlink(target, os.path.join(self.home, name))

        # X11 обязателен: под Wayland XTEST до приложения не доходит, а broadway
        # лишает его AT-SPI-контекста целиком
        env = dict(os.environ, HOME=self.home, GDK_BACKEND="x11")
        env.pop("WAYLAND_DISPLAY", None)
        self.proc = subprocess.Popen(
            [BINARY],
            env=env,
            cwd=REPO_ROOT,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
        try:
            self._accessible = self._wait_for_app()
        except BaseException:
            # Приложение не поднялось — фикстура до close() не дойдёт, потому
            # что объект так и не будет создан. Убираем за собой сами.
            self.close()
            raise

        self._xdisplay = None
        self._xwindow = None

    # --- жизненный цикл ---

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()

    def close(self):
        if self.proc.poll() is None:
            self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
        shutil.rmtree(self.home, ignore_errors=True)

    def _wait_for_app(self):
        """Ищет своё приложение по PID, а не по имени — чтобы не поймать чужой экземпляр."""
        desktop = Atspi.get_desktop(0)
        for _ in _deadline(STARTUP_TIMEOUT):
            if self.proc.poll() is not None:
                out = self.proc.stdout.read().decode(errors="replace")
                raise AssertionError(f"grustyfm завершился при старте:\n{out}")
            for i in range(desktop.get_child_count()):
                node = desktop.get_child_at_index(i)
                if node is None:
                    continue
                try:
                    if Atspi.Accessible.get_process_id(node) == self.proc.pid:
                        return node
                except Exception:
                    continue
        raise Timeout("приложение не появилось на a11y-шине")

    # --- путь к файлам ---

    def path(self, *parts):
        """Абсолютный путь внутри изолированного HOME."""
        return os.path.join(self.home, *parts)

    def exists(self, *parts):
        return os.path.exists(self.path(*parts))

    def lexists(self, *parts):
        """Существует ли запись, не идя по символической ссылке."""
        return os.path.lexists(self.path(*parts))

    # --- окна ---

    def window_titles(self):
        return [
            self._accessible.get_child_at_index(i).get_name()
            for i in range(self._accessible.get_child_count())
        ]

    def main_window(self):
        return self._accessible.get_child_at_index(0)

    def app_root(self):
        """Корень приложения: его дети — все открытые окна.

        Нужен для диалогов без заголовка (GtkAlertDialog), которые из
        main_window() не видны.
        """
        return self._accessible

    def wait_for_dialog(self, title, timeout=ACTION_TIMEOUT):
        """Ждёт окно с заданным заголовком и возвращает его."""
        for _ in _deadline(timeout):
            for i in range(self._accessible.get_child_count()):
                win = self._accessible.get_child_at_index(i)
                if win is not None and win.get_name() == title:
                    return win
        raise Timeout(f"диалог {title!r} не появился; открыто: {self.window_titles()}")

    def wait_for_dialog_closed(self, title, timeout=ACTION_TIMEOUT):
        for _ in _deadline(timeout):
            if title not in self.window_titles():
                return
        raise Timeout(f"диалог {title!r} не закрылся")

    # --- поиск виджетов ---

    def find(self, role, label=None, root=None, timeout=ACTION_TIMEOUT):
        """Первый виджет с заданной ролью (и, опционально, именем)."""
        root = root if root is not None else self.main_window()
        for _ in _deadline(timeout):
            hit = _search(root, role, label)
            if hit is not None:
                return hit
        raise Timeout(f"не найден {role} {label!r}")

    def find_all(self, role, root=None):
        root = root if root is not None else self.main_window()
        found = []
        _collect(root, role, found)
        return found

    def click(self, label, root=None):
        """Нажимает кнопку по её подписи."""
        button = self.find("push button", label, root=root)
        if not button.do_action(0):
            raise AssertionError(f"не удалось нажать {label!r}")

    def type_into(self, widget, text):
        """Вписывает текст в поле ввода."""
        Atspi.EditableText.set_text_contents(widget, text)

    # --- клавиатура ---

    def _ensure_x_focus(self):
        """Отдаёт окну приложения X-фокус ввода — только если некому больше.

        Без оконного менеджера фокус не назначен никому и XTEST-события уходят
        в никуда, поэтому ставим его сами. Если же WM есть, вмешиваться нельзя:
        он переродительствует окно во фрейм, и попытка сфокусировать фрейм
        наоборот отбирает фокус у приложения (проверено на openbox — переставали
        работать даже оконные акселераторы).
        """
        if self._xwindow is not None or _has_window_manager():
            return
        from Xlib import X, display as xdisplay

        self._xdisplay = xdisplay.Display()
        root = self._xdisplay.screen().root
        pid_atom = self._xdisplay.intern_atom("_NET_WM_PID")

        best = None
        for win in root.query_tree().children:
            try:
                if win.get_attributes().map_state != X.IsViewable:
                    continue
                geom = win.get_geometry()
                if geom.width < 200 or geom.height < 200:
                    continue
                prop = win.get_full_property(pid_atom, X.AnyPropertyType)
                if prop and prop.value[0] == self.proc.pid:
                    best = win
                    break
                best = best or win
            except Exception:
                continue
        if best is None:
            raise AssertionError(
                "X-окно приложения не найдено — тесты запущены не под X11? "
                "Нужен env -u WAYLAND_DISPLAY xvfb-run -a dbus-run-session -- …"
            )
        best.set_input_focus(X.RevertToParent, X.CurrentTime)
        self._xdisplay.sync()
        self._xwindow = best
        time.sleep(0.3)

    def _keycode(self, keysym):
        from Xlib import display as xdisplay

        if self._xdisplay is None:
            self._xdisplay = xdisplay.Display()
        return self._xdisplay.keysym_to_keycode(keysym)

    def press(self, key, times=1, mods=()):
        """Нажимает клавишу: ``press("F5")``, ``press("Down", times=2)``,
        ``press("a", mods=["ctrl"])``.

        Ввод идёт напрямую через XTEST, а не через ``Atspi.generate_keyboard_event``:
        у последнего аргумент означает keysym для ``SYM``, но keycode для
        ``PRESS``/``RELEASE``, из-за чего сочетания с модификаторами собрать
        не удаётся — они молча не доходят.
        """
        from Xlib import X
        from Xlib.ext import xtest

        keysym = KEY.get(key)
        if keysym is None:
            raise KeyError(f"неизвестная клавиша {key!r}; известные: {sorted(KEY)}")
        for mod in mods:
            if mod not in MODIFIER:
                raise KeyError(f"неизвестный модификатор {mod!r}; известные: {sorted(MODIFIER)}")

        self._ensure_x_focus()
        self._keycode(keysym)  # гарантирует, что соединение с X открыто
        mod_codes = [self._keycode(MODIFIER[m]) for m in mods]
        key_code = self._keycode(keysym)

        def send(event, code):
            xtest.fake_input(self._xdisplay, event, code)
            self._xdisplay.sync()
            time.sleep(0.05)

        for _ in range(times):
            for code in mod_codes:
                send(X.KeyPress, code)
            send(X.KeyPress, key_code)
            send(X.KeyRelease, key_code)
            for code in reversed(mod_codes):
                send(X.KeyRelease, code)
            time.sleep(0.3)

    def select_current_row(self):
        """Выделяет строку под курсором.

        ``Shift+Down`` расширяет выделение от курсора: у ``GtkMultiSelection``
        выделение не следует за фокусом, а ``Ctrl+Space`` в ColumnView не
        срабатывает — проверено. Для последней строки списка расширять некуда,
        поэтому выделяется ровно она.
        """
        self.press("Down", mods=["shift"])

    def focused_row(self):
        """Имя строки под курсором в списке файлов, либо None.

        Основной способ понять, где находится клавиатурный курсор: интерфейс
        Selection список не выставляет (ограничение GTK4), но состояние FOCUSED
        у строк отдаётся корректно.
        """
        for row in self.find_all("table row"):
            if row.get_state_set().contains(Atspi.StateType.FOCUSED):
                return row.get_name()
        return None

    def focus_row(self, name, limit=12):
        """Ведёт курсор вниз до строки с заданным именем."""
        for _ in range(limit):
            if self.focused_row() == name:
                return
            self.press("Down")
        raise Timeout(f"не удалось довести курсор до {name!r}; сейчас {self.focused_row()!r}")

    def selection_active(self):
        """Активна ли кнопка «F3 Просмотр».

        Это не «есть ли выделение», а «выбран ли просматриваемый объект»:
        update_button_states (app/helpers.rs) гасит кнопку для директорий.
        """
        button = self.find("push button", "F3 Просмотр")
        return button.get_state_set().contains(Atspi.StateType.ENABLED)

    # --- содержимое панелей ---

    def panel_files(self, side=0, timeout=ACTION_TIMEOUT):
        """Имена файлов в панели: 0 — левая, 1 — правая."""
        for _ in _deadline(timeout):
            tables = self.find_all("tree table")
            if len(tables) > side:
                names = [
                    cell.get_name()
                    for cell in self.find_all("table cell", root=tables[side])
                    if cell.get_name()
                ]
                if names:
                    return names
        raise Timeout(f"панель {side} не наполнилась")

    def wait_for_file_in_panel(self, name, side=0, timeout=ACTION_TIMEOUT):
        """Ждёт появления имени в списке — панель обновляется асинхронно."""
        for _ in _deadline(timeout):
            if name in self.panel_files(side, timeout=0.5):
                return
        raise Timeout(f"{name!r} не появился в панели {side}")


def _search(node, role, label, depth=0):
    if node.get_role_name() == role and (label is None or node.get_name() == label):
        return node
    if depth >= 12:
        return None
    for i in range(node.get_child_count()):
        child = node.get_child_at_index(i)
        if child is None:
            continue
        hit = _search(child, role, label, depth + 1)
        if hit is not None:
            return hit
    return None


def _collect(node, role, out, depth=0):
    if node.get_role_name() == role:
        out.append(node)
    if depth >= 12:
        return
    for i in range(node.get_child_count()):
        child = node.get_child_at_index(i)
        if child is not None:
            _collect(child, role, out, depth + 1)
