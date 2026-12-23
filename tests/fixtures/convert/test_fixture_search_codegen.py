import re
from playwright.sync_api import Page, expect


def test_example(page: Page) -> None:
    page.goto("http://127.0.0.1:8099/")
    page.get_by_label("User").click()
    page.get_by_label("User").fill("qa.user")
    page.get_by_placeholder("Password").click()
    page.get_by_placeholder("Password").fill("not-a-real-password")
    page.get_by_role("button", name="Sign in").click()
    expect(page.get_by_role("heading")).to_contain_text("Record search")
    page.get_by_placeholder("Record ID").click()
    page.get_by_placeholder("Record ID").fill("REC-0042")
    page.get_by_role("button", name="Search").click()
    expect(page.locator("#result")).to_contain_text("Example, Alice")
    expect(page.get_by_role("cell", name="Item 3", exact=True)).to_be_visible()
    expect(page).to_have_url(re.compile(r".*/app"))
    page.get_by_role("link", name="Sign out").click()
