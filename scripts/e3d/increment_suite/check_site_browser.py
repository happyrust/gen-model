"""Optional Playwright smoke test. Uses an in-memory Design double, never a project."""
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
from unittest.mock import patch

from playwright.sync_api import expect, sync_playwright

from site_console import local_server
from test_site_console import E, X, Z, FakeDesign, export_stub


def run(page, design):
    get = page.locator
    expect(get("#scan")).to_be_enabled()
    get("#scan").click()
    expect(get("#sites input")).to_have_count(1)
    expect(get("#filtered")).to_contain_text("当前可选 1 个")
    get("#type").select_option("both")
    get("#random").click()
    expect(get("#chosen")).to_have_text("1")
    expect(get("#preview")).to_be_disabled()
    get("#dest").select_option("42")
    get("#preview").click()
    expect(get("#dialog")).to_be_visible()
    get("#cancel").click()
    expect(get("#dialog")).to_be_hidden()
    assert not design.writes
    get("#preview").click()
    design.fail_after_save = True
    get("#confirm").click()
    expect(get("#recover")).to_be_visible()
    assert design.writes == ["site_clone"]
    get("#recover").click()
    expect(get("#events")).to_contain_text("中断后已补核")
    expect(get("#recover")).to_be_hidden()
    assert design.writes == ["site_clone"]
    for i, (op, rid) in enumerate([("move", E), ("resize", X), ("add", E), ("remove", Z)], 1):
        get('button[data-page="copies"]').click()
        get("#op").select_option(op)
        get("#member").fill(rid)
        expect(get("#items button")).to_have_count(1)
        get("#suggest").click()
        expect(get("#items .recommended")).to_have_count(1)
        expect(get("#memberNote")).to_contain_text(rid)
        assert len(design.writes) == i
        get("#items button").click()
        expect(get("#dialog")).to_contain_text(rid)
        if op == "move":
            page.reload()
            expect(get("#dialog")).to_be_visible()
            page.keyboard.press("Escape")
            expect(get("#dialog")).to_be_hidden()
            assert design.writes == ["site_clone"]
            get('button[data-page="copies"]').click()
            get("#op").select_option(op)
            get("#items button").click()
        get("#confirm").click()
        expect(get("#events .pending")).to_have_count(i)
        assert len(design.writes) == i + 1
    assert design.writes == ["site_clone", "site_move", "site_resize", "site_add", "site_remove"]
    expect(get("#events")).to_contain_text("中断后已补核")
    expect(get("#coverage")).to_have_text("四项均已在 Design 执行")
    expect(get("#refresh")).to_be_disabled()
    with page.expect_download() as download:
        get("#download").click()
    doc = json.loads(download.value.path().read_bytes())
    assert sum(row["stage"] == "design_verified" for row in doc["events"]) == 4
    assert "confirmation" not in str(doc)
    for width in (390, 900, 1360):
        page.set_viewport_size({"width": width, "height": 820})
        for tab in ("source", "copies", "audit"):
            get(f'button[data-page="{tab}"]').click()
            assert page.evaluate("document.body.scrollWidth <= window.innerWidth"), (tab, width)
    get('button[data-page="copies"]').click()
    get("#op").select_option("remove")
    expect(get("#suggest")).to_be_disabled()
    expect(get("#items button")).to_have_count(0)


def main():
    errors = []
    with TemporaryDirectory() as directory, sync_playwright() as api:
        driver = FakeDesign(Path(directory))
        browser = api.chromium.launch(channel=os.getenv("SITE_TEST_CHANNEL") or None, headless=True)
        with (patch("site_session.members", lambda obj, clone: obj),
              patch("site_session.export_evidence", export_stub), local_server(driver) as server):
            thread = Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                page = browser.new_page()
                page.on("pageerror", lambda exc: errors.append(str(exc)))
                page.goto(server.link)
                run(page, driver)
                assert not errors, errors
            finally:
                browser.close()
                server.shutdown()
                thread.join()
    print("SITE selector browser smoke passed with simulated Design")


if __name__ == "__main__":
    main()
