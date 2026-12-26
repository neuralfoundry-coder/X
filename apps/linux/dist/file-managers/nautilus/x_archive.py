# Nautilus의 컨텍스트 메뉴 (FR-ARC-080). /usr/share/nautilus-python/extensions/에 놓는다.
# nautilus-python이 없으면 읽히지 않을 뿐이다. 누르면 x-agent에 파일과 동작 이름만 넘긴다.
import locale
import subprocess

from gi.repository import GObject, Nautilus

ARCHIVE_TYPES = {
    "application/zip",
    "application/x-7z-compressed",
    "application/vnd.rar",
    "application/x-tar",
    "application/x-compressed-tar",
    "application/x-bzip2-compressed-tar",
    "application/x-xz-compressed-tar",
    "application/x-zstd-compressed-tar",
    "application/gzip",
    "application/x-bzip2",
    "application/x-xz",
    "application/zstd",
}

EXTRACT = [
    ("archive.extract.smart", "알아서 풀기", "Smart Extract"),
    ("archive.extract.here", "여기에 풀기", "Extract Here"),
    ("archive.extract.to", "다음 위치에 풀기…", "Extract To…"),
    ("archive.browse.open", "내용 보기", "Browse Archive"),
]
COMPRESS = [
    ("archive.create.quick", "바로 압축", "Quick Compress"),
    ("archive.create.custom", "압축 옵션…", "Compress with Options…"),
]


class XArchiveMenu(GObject.GObject, Nautilus.MenuProvider):
    # Nautilus 4는 파일만, 3은 창과 파일을 넘긴다.
    def get_file_items(self, *args):
        files = [f for f in args[-1] if f.get_uri_scheme() == "file"]
        if not files:
            return []
        archives = all(f.get_mime_type() in ARCHIVE_TYPES for f in files)
        korean = (locale.getlocale(locale.LC_MESSAGES)[0] or "").startswith("ko")
        items = []
        for action, ko, en in EXTRACT if archives else COMPRESS:
            item = Nautilus.MenuItem(name="X::" + action, label="X: " + (ko if korean else en))
            item.connect("activate", self.run, action, [f.get_location().get_path() for f in files])
            items.append(item)
        return items

    def run(self, _item, action, paths):
        subprocess.Popen(["x-agent", "--files", action, *paths], close_fds=True)
