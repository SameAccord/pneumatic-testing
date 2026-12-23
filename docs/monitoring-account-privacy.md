# The monitoring account in the hospital's audit trails

This page is for the hospital's **privacy officer** and the people who review access to
patient data. pneumatic-monitor signs in to the application on a schedule, around the clock,
to prove that it works. Each of those sign-ins is real, so it appears in the same audit trails
as a person's. This page lists what to expect there, how to keep it away from real patients,
and what to agree before the first site goes live.

## The accounts involved

| Account | Where | What it is for | Created by |
|---|---|---|---|
| Windows account, such as the local `pneumatic-monitor` or a gMSA | the server | runs the scheduled task | `pneumatic-monitor install` (random password nobody sees; batch logon only, no console, RDP or network logon) |
| Application account, such as `svc-pneumatic-monitor` | the application | signs in for `browser` checks | the hospital, in the application's user administration |
| SQL Server login | the database | `sql`, `sql_freshness`, `sql_proc` and `sql_compare` checks | the hospital's DBA (read-only) |

The application and SQL passwords live in Windows Credential Manager, readable only by the
Windows account that runs the task. They never appear in the checks file or in any report.

## What appears in audit trails, and how often

With the default schedule (every 5 minutes, so 288 runs a day) and one `browser` check:

| Audit trail | What is recorded | About how many a day |
|---|---|---|
| Windows Security log on the server | logon of the task account (event 4624, logon type 4 "batch") and its logoff; process creation (4688), if the hospital records it, for `pneumatic-monitor.exe` and the browser | 288 logons; a few process events per run |
| **The application's own audit log** | a sign-in by the application account, the screens the check opens, and **every patient record it opens** | 288 sign-ins; 288 record views per record the check opens |
| SQL Server audit, if on | logins and queries by the monitoring login | 288 per SQL check |
| Web server logs (IIS) | the requests, from the server's own address, with a headless browser's user agent | a few dozen requests per run |
| Application event log | pneumatic-monitor's own events (source `pneumatic-monitor`): status changes only, no patient data | a handful, when something changes |

The most important row is the application's audit log. If a check opens a patient record, that
record shows an access every five minutes, forever. A real patient's access report would fill
with an account nobody recognises, and privacy-monitoring tools that look for unusual access
would flag it again and again.

## Keep the checks on a test patient

- **Use a test patient that exists only for monitoring.** Give it a name nobody could
  mistake for a person, such as `ZZTEST, MONITOR`, and a record number from a range kept for
  test records. Flag it as a test patient in the source system (the EHR), so it is left out of
  census counts, worklists, clinical reports and quality measures, and so the flag travels
  with it into the downtime copy.
- **The checks open only that record.** Write the record number into the checks file and
  review the file (the `validate` command lists every check) before a site goes live and on
  every change.
- **The application account can see only what the checks need.** It needs a read-only role
  with no print, export or administration rights. Printing and exporting create their own
  audit entries, and no check needs them.
- **Agree on an annotation, not a blind spot.** Ask the team that runs privacy monitoring to
  recognise the application account accessing the test patient as expected. Do **not** exclude
  the account from monitoring altogether. Instead, alert when it opens **any other** record:
  that means a misconfigured check or a misused account, and someone should look.

## Make the accounts recognisable

- Name them so a reviewer understands them at a glance: `svc-pneumatic-monitor`, not
  `user17`.
- Record each one in the hospital's account inventory: an owner (a named person or team),
  its purpose ("synthetic availability checks of the downtime application"), the systems it
  reaches, and a review date.
- Put the same facts in the application account's description field, where the
  application has one.
- Change the application and SQL passwords as hospital policy requires:
  `pneumatic-monitor credential set NAME --for-task` stores the new one for the task without
  anyone seeing it again.

## What pneumatic-monitor itself keeps

- **The last report** (`C:\ProgramData\pneumatic-monitor\state\last.json`) and **the Event Log
  entries**: check names, statuses, timings and messages. Values that look like personal data
  (social security numbers, phone numbers, email addresses, card numbers and the like) and
  every secret the checks file reads are masked before anything is written.
- **No screenshots, no page contents, no query results.** Browser checks take no screenshots.
  SQL checks report counts and timings, never values.
- **No copies of the application's data.** The browser profile is a throwaway folder,
  deleted after each check.

## Reducing the volume

If 288 sign-ins a day is more than the hospital wants in its audit log, run the browser
check less often than the cheap checks. Use two checks files and two tasks, such as
`http`, `tls` and `sql` checks every 5 minutes and the `browser` sign-in every 15 or 30
minutes (`pneumatic-monitor install --task-name ... --every 15m`). The checks that need no
sign-in still catch most outages within minutes.

## Checklist before the first site goes live

- [ ] Test patient created, flagged as test in the source system, and present in the
      downtime copy.
- [ ] The checks file opens only that record; reviewed with `pneumatic-monitor validate`.
- [ ] Application account: read-only role, no print or export, description filled in.
- [ ] SQL login: read-only, only the databases the checks read.
- [ ] Accounts recorded in the account inventory with an owner and a review date.
- [ ] Privacy monitoring knows to expect the account on the test patient, and alerts when it
      opens any other record.
- [ ] Schedule agreed (how often the browser check signs in).
- [ ] Password changes planned (who runs `credential set`, and when).

This supports the hospital's own policies on minimum necessary access and audit review. It
does not replace them, and the privacy officer decides what is acceptable at each site.
