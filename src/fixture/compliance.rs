//! Fixture pages for the permissions grid ([`crate::permgrid`]), with roles `admin` and `clerk`
//! (sign in as `admin...` or anything else). Synthetic content only.
//!
//! - `/chart`: a patient chart both roles may open. **Print** is enabled for admin and
//!   disabled for clerk; **Delete record** is offered to admin only; **Export** is offered to
//!   clerk too (broken: the rules reserve it for admin).
//! - `/reports/census`: admin only, done right (403 page for clerk, sign-in for no session).
//! - `/reports/audit-trail`: should be admin only, but any signed-in user gets it (broken).
//! - `/reports/denied-inline`: admin only, refused with a 200 "access denied" page on the same
//!   URL, as Blazor's `<NotAuthorized>` does.

use super::{Resp, redirect, resp};

const CHART: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Patient chart</title>/*STYLE*/</head>
<body><h1>Patient chart</h1>
<p>Example, Alice · REC-0042 · ICU bed 4</p>
<table id="vitals"><thead><tr><th>Time</th><th>Pulse</th><th>BP</th></tr></thead>
<tbody><tr><td>08:00</td><td>72</td><td>118/76</td></tr><tr><td>12:00</td><td>75</td><td>121/79</td></tr></tbody></table>
<div id="actions">
<button id="print"/*PRINT*/>Print</button>
/*DELETE*/
<button id="export">Export</button>
</div></body></html>"#;

const CENSUS: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Census</title>/*STYLE*/</head>
<body><h1>Unit census</h1><table id="census"><thead><tr><th>Unit</th><th>Beds</th><th>Occupied</th></tr></thead>
<tbody><tr><td>ICU</td><td>12</td><td>10</td></tr><tr><td>MED</td><td>30</td><td>24</td></tr><tr><td>SURG</td><td>20</td><td>17</td></tr></tbody></table></body></html>"#;

const AUDIT_TRAIL: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Audit trail</title>/*STYLE*/</head>
<body><h1>Audit trail</h1><table id="trail"><thead><tr><th>When</th><th>User</th><th>Action</th></tr></thead>
<tbody><tr><td>08:14</td><td>clerk.example</td><td>viewed chart</td></tr>
<tr><td>08:20</td><td>admin.example</td><td>changed a role</td></tr>
<tr><td>09:02</td><td>nurse.example</td><td>printed census</td></tr></tbody></table></body></html>"#;

const DENIED_INLINE: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Downtime settings</title>/*STYLE*/</head>
<body>/*BODY*/</body></html>"#;

const SETTINGS: &str = r#"<h1>Downtime settings</h1><form><label>Sync interval <input value="15"></label>
<label>Retention days <input value="30"></label><label>Print server <input value="print01.example.test"></label></form>"#;

const NOT_AUTHORIZED: &str = r#"<p class="denied">You are not authorized to view this page.</p>"#;

const DENIED: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Access denied</title>/*STYLE*/</head>
<body><h1 id="denied">Access denied</h1><p>Your account cannot open this page.</p></body></html>"#;

pub(super) fn route(p: &str, role: Option<&str>, html: &dyn Fn(&str) -> Vec<u8>) -> Option<Resp> {
    let page = |b: Vec<u8>| {
        resp(
            "200 OK",
            "text/html; charset=utf-8",
            "Cache-Control: no-store\r\n",
            b,
        )
    };
    let admin = role == Some("admin");
    Some(match (p, role) {
        (
            "/chart" | "/reports/census" | "/reports/audit-trail" | "/reports/denied-inline",
            None,
        ) => redirect("/", ""),
        ("/chart", Some(_)) => page(html(
            &CHART
                .replace("/*PRINT*/", if admin { "" } else { " disabled" })
                .replace(
                    "/*DELETE*/",
                    if admin {
                        r#"<button id="delete">Delete record</button>"#
                    } else {
                        ""
                    },
                ),
        )),
        ("/reports/census", Some(_)) if !admin => resp(
            "403 Forbidden",
            "text/html; charset=utf-8",
            "Cache-Control: no-store\r\n",
            html(DENIED),
        ),
        ("/reports/census", Some(_)) => page(html(CENSUS)),
        ("/reports/audit-trail", Some(_)) => page(html(AUDIT_TRAIL)),
        ("/reports/denied-inline", Some(_)) => page(html(
            &DENIED_INLINE.replace("/*BODY*/", if admin { SETTINGS } else { NOT_AUTHORIZED }),
        )),
        _ => return None,
    })
}
