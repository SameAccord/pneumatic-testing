//! Browser checks for reading the screen (`ocr=` selectors and `Tab::ocr`) on a page whose
//! text is drawn on a `<canvas>`, so nothing of it is in the DOM.
//!
//! Skipped (with a note) when no Chrome or Edge is installed, or when the OCR engine cannot
//! run here (not Windows, or no Windows language with OCR installed).

use std::time::Duration;

use pneumatic::{Driver, LaunchOptions, Tab, expect};

async fn setup() -> Option<(Driver, String)> {
    if pneumatic::driver::find_chrome().is_none() {
        eprintln!("no Chrome or Edge found: skipping the OCR checks");
        return None;
    }
    if let Err(e) = pneumatic::ocr::check_available(None) {
        eprintln!("skipping the OCR checks: {e}");
        return None;
    }
    let (addr, _task) = pneumatic::fixture::serve("127.0.0.1:0").await.unwrap();
    let opts = LaunchOptions {
        timeout: Duration::from_secs(8),
        no_sandbox: std::env::var_os("CI").is_some() && cfg!(target_os = "linux"),
        headless: std::env::var_os("PNEUMATIC_TEST_HEADED").is_none(),
        ..LaunchOptions::default()
    };
    let driver = Driver::launch(opts).await.unwrap();
    Some((driver, format!("http://{addr}")))
}

/// A ward board drawn on a canvas: three lines of text, and every click recorded in canvas
/// coordinates. `window.__lines[i]` is line i's box `[x0, y0, x1, y1]`.
const BOARD: &str = r#"
document.body.innerHTML = '<h1>Ward board</h1><canvas id="board" width="640" height="260" ' +
  'style="display:block;margin:30px 0 0 40px"></canvas><div style="height:2000px"></div>';
const c = document.getElementById('board'), g = c.getContext('2d');
g.fillStyle = '#fff'; g.fillRect(0, 0, c.width, c.height);
g.fillStyle = '#111'; g.font = '24px Arial, sans-serif'; g.textBaseline = 'alphabetic';
window.__lines = [];
[['Bed 12 Example Alice', 60], ['Discharge patient', 140], ['Bed 14 Example Bob', 220]].forEach(([t, y]) => {
  g.fillText(t, 30, y);
  window.__lines.push([30, y - 20, 30 + g.measureText(t).width, y + 6]);
});
window.__clicks = [];
c.addEventListener('click', e => {
  const r = c.getBoundingClientRect();
  window.__clicks.push([e.clientX - r.left, e.clientY - r.top]);
});
0
"#;

async fn board(tab: &Tab, base: &str) {
    tab.goto(&format!("{base}/mouse")).await.unwrap();
    tab.eval(BOARD).await.unwrap();
}

/// The last click, and whether it landed inside line `i`'s box.
async fn last_click_on_line(tab: &Tab, i: usize) -> (Vec<f64>, bool) {
    let v = tab
        .eval(&format!(
            "(() => {{ const k = __clicks[__clicks.length - 1], b = __lines[{i}]; \
             return [k, !!k && k[0] >= b[0] && k[0] <= b[2] && k[1] >= b[1] && k[1] <= b[3]]; }})()"
        ))
        .await
        .unwrap();
    let k = v[0]
        .as_array()
        .map(|a| a.iter().filter_map(|n| n.as_f64()).collect())
        .unwrap_or_default();
    (k, v[1].as_bool() == Some(true))
}

#[tokio::test]
async fn reads_and_clicks_text_drawn_on_a_canvas() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    let tab = driver.new_tab().await.unwrap();
    board(&tab, &base).await;

    // everything in the canvas's area, with boxes in viewport pixels
    let read = tab.ocr(Some("#board")).await.unwrap();
    let text = read.text();
    assert!(text.contains("Discharge patient"), "read: {text:?}");
    assert!(text.contains("Bed 14"), "read: {text:?}");
    assert!(
        !text.contains("Ward board"),
        "the heading is outside the scope: {text:?}"
    );

    // click drawn words: the canvas gets the click inside them
    tab.click("#board >> ocr=Discharge patient").await.unwrap();
    let (k, inside) = last_click_on_line(&tab, 1).await;
    assert!(inside, "click at {k:?} missed \"Discharge patient\"");

    // a regular expression and nth: the second "Bed nn" line
    tab.click("ocr=/Bed \\d+/ >> nth=1").await.unwrap();
    let (k, inside) = last_click_on_line(&tab, 2).await;
    assert!(inside, "click at {k:?} missed the second bed line");

    // whole page, no scope: the heading is read too
    expect(&tab, "ocr=Ward board")
        .to_be_visible()
        .await
        .unwrap();
    expect(&tab, "#board >> ocr=Bed")
        .to_have_count(2)
        .await
        .unwrap();
    expect(&tab, "#board >> ocr=Bed 14")
        .to_contain_text("Bob")
        .await
        .unwrap();
    expect(&tab, "#board >> ocr=Transfer")
        .timeout(Duration::from_secs(2))
        .to_be_hidden()
        .await
        .unwrap();
    driver.close().await.unwrap();
}

/// One engine reads one picture at a time ("Another RecognizeAsync operation is already
/// running"): reads at once, from two tabs or the second look's threads, each get their own.
#[tokio::test]
async fn reads_at_once_from_many_threads_all_succeed() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    let tab = driver.new_tab().await.unwrap();
    board(&tab, &base).await;
    let png = tab.element_screenshot("#board").await.unwrap();
    let img = pneumatic::visual::Image::decode(&png).unwrap();
    let bgra: Vec<u8> = img
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|q| [q[2], q[1], q[0], 255])
        .collect();
    let (w, h) = (img.width, img.height);
    std::thread::scope(|scope| {
        let readers: Vec<_> = (0..6)
            .map(|_| {
                scope.spawn(|| {
                    (0..3)
                        .map(|_| {
                            pneumatic::ocr::recognize_bgra(&bgra, w, h, None).map(|r| r.text())
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        for r in readers {
            for read in r.join().unwrap() {
                let text = read.expect("a read at the same time as others");
                assert!(text.contains("Discharge patient"), "read: {text:?}");
            }
        }
    });
    driver.close().await.unwrap();
}

#[tokio::test]
async fn waits_for_drawn_text_and_reports_what_it_read() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    let mut tab = driver.new_tab().await.unwrap();
    board(&tab, &base).await;

    // text drawn later: the click waits for it
    tab.eval(
        "setTimeout(() => { const g = board.getContext('2d'); g.font = '24px Arial'; \
         g.fillText('Saved', 400, 140); window.__lines.push([400, 120, 400 + g.measureText('Saved').width, 146]); }, 700); 0",
    )
    .await
    .unwrap();
    tab.click("#board >> ocr=\"Saved\"").await.unwrap();
    let (k, inside) = last_click_on_line(&tab, 3).await;
    assert!(inside, "click at {k:?} missed \"Saved\"");

    // and then it goes
    tab.eval("setTimeout(() => board.getContext('2d').clearRect(380, 100, 260, 60), 500); 0")
        .await
        .unwrap();
    expect(&tab, "#board >> ocr=\"Saved\"")
        .not()
        .to_be_visible()
        .await
        .unwrap();

    // a miss times out naming what was on screen
    tab.set_timeout(Duration::from_millis(1500));
    let e = tab
        .click("#board >> ocr=Transfer to ICU")
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("no text on screen"), "{e}");
    assert!(
        e.contains("Discharge"),
        "the failure should say what it read: {e}"
    );

    // no element behind a match: actions that need one say so
    let e = tab
        .fill("ocr=Discharge", "x")
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("read off the screen"), "{e}");
    let e = tab
        .click("ocr=Discharge >> .x")
        .await
        .unwrap_err()
        .to_string();
    // only anchors may follow `ocr=`, and the error lists them
    assert!(e.contains("only these may follow it"), "{e}");
    assert!(e.contains("`near=`"), "{e}");
    driver.close().await.unwrap();
}

#[tokio::test]
async fn clicks_land_on_high_dpi_and_scrolled_pages() {
    let Some((driver, base)) = setup().await else {
        return;
    };
    let tab = driver.new_tab().await.unwrap();
    tab.set_viewport(900, 500, 2.0, false).await.unwrap();
    board(&tab, &base).await;
    // push the canvas below the fold: the action scrolls it into view first
    tab.eval("document.querySelector('h1').style.marginBottom = '900px'; 0")
        .await
        .unwrap();
    tab.click("#board >> ocr=Discharge patient").await.unwrap();
    let (k, inside) = last_click_on_line(&tab, 1).await;
    assert!(
        inside,
        "click at {k:?} missed \"Discharge patient\" at pixel ratio 2"
    );
    driver.close().await.unwrap();
}
