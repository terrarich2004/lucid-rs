"""Run with python3 tests/lumen_model.py and PySide6 Essentials (Qt 6).

Exercise the production Tab and Qt ListModel offscreen. Only shell imports and
the daemon are stubbed. No user files, display server or live services needed.
"""

import os
import unittest
from pathlib import Path

from PySide6.QtCore import QUrl
from PySide6.QtGui import QGuiApplication
from PySide6.QtQml import QQmlComponent, QQmlEngine

TAB = Path(__file__).resolve().parents[1] / "quickshell/lucidlumen/Tab.qml"


class LumenModel(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
        cls.app = QGuiApplication.instance() or QGuiApplication([])
        cls.engine = QQmlEngine()
        source = TAB.read_text(encoding="utf-8")
        cls.source = source.replace("import qs\n", "").replace("import qs.lucidicons\n", "")

    def exercise(self, scenario):
        # Supply required properties at creation to keep production bindings intact.
        component = QQmlComponent(self.engine)
        script = self.source.rstrip()[:-1] + """
    function exercise() {
        function check(ok, context) {
            if (!ok)
                throw new Error(context);
        }
        function file(name) {
            return { name: name, uri: "file:///" + name };
        }
        function names() {
            let result = [];
            for (let i = 0; i < count; i++)
                result.push(model.get(i).name);
            return result.join(",");
        }
""" + scenario + """
        return true;
    }
}
"""
        component.setData(script.encode(), QUrl())
        self.assertTrue(component.isReady(), component.errorString())
        stub = self.engine.evaluate("""({
            call: () => {},
            titleFor: () => "",
            prefs: { foldersFirst: true },
            sortOf: () => ({ key: "name", desc: false })
        })""")
        tab = component.createWithInitialProperties({"app": stub, "vid": "test"})
        self.assertIsNotNone(tab, component.errorString())
        self.assertIs(tab.exercise(), True)

    def test_reorder(self):
        self.exercise("""
        searching = true;
        searchDone = false;
        let values = [];
        for (let i = 0; i < 1000; i++)
            values.push(file("item" + i));
        raw = values;
        apply();
        selectOnly(123);
        raw = raw.slice().reverse();
        apply();
        check(index[values[123].uri] === 876 && sel[values[123].uri], "selection");
        for (let i = 0; i < count; i++)
            check(model.get(i).uri === raw[i].uri && index[raw[i].uri] === i, "order");
        raw = [values[2], file("new"), values[8], values[2]];
        apply();
        check(names() === "item2,new,item8,item2" && selCount === 0, "insert and remove");
        raw = [values[8], values[2], values[2], file("new")];
        apply();
        check(names() === "item8,item2,item2,new", "duplicate URI");
        """)

    def test_listing_and_thumbnails(self):
        self.exercise("""
        let a = file("a2"), b = file("a10");
        onList({ path: path, reset: true, items: [b, a] });
        onList({ path: path, items: [file("a02")] });
        check(count === 2 && raw.length === 2, "first batch isolation");
        filter = "10";
        apply();
        onThumb(a.uri, "preview");
        filter = "";
        onListDone({ path: path });
        check(names() === "a2,a02,a10" && model.get(0).thumb === "preview", "filtered row");
        raw = [file("a2")];
        apply();
        onThumb(a.uri, "replacement");
        check(a.thumb === "preview" && raw[0].thumb === "replacement", "new listing");
        """)

    def test_search_and_chooser(self):
        self.exercise("""
        searching = true;
        searchDone = false;
        onSearch({ reset: true, items: [file("b.png")] });
        selectOnly(0);
        onSearch({ items: [file("a.JPG"), file("c.txt")] });
        check(names() === "b.png,a.JPG,c.txt" && selCount === 1, "batch order");
        rules = [[0, "*.jpg"], [1, "image/*"]];
        let picture = file("d.png");
        picture.mime = "image/png";
        onSearch({ items: [picture, file("e.txt")] });
        check(names() === "a.JPG,d.png" && selCount === 0, "chooser rules");
        rules = null;
        filter = "png";
        onSearch({ items: [file("a.png")] });
        check(names() === "b.png,d.png,a.png", "text filter");
        onSearchDone({ truncated: true });
        check(names() === "a.png,b.png,d.png" && searchTruncated, "final sort");
        """)


if __name__ == "__main__":
    unittest.main()
