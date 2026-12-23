# Blazor Hybrid fixture app

A small Windows Forms app that hosts a Blazor UI in a `BlazorWebView` (WebView2), with
synthetic data. pneumatic's desktop tests launch it and drive its WebView over the DevTools
protocol (see `src/desktop.rs` and the README section "Windows desktop apps").

```
dotnet build fixtures/blazor-hybrid -c Release
cargo run --example desktop_flow -- fixtures/blazor-hybrid/bin/Release/net10.0-windows/PneumaticHybridFixture.exe
```

Needs Windows, the .NET 10 SDK and the WebView2 runtime (part of Windows 11 and current
Windows 10 and Windows Server builds).

What it has:

- Sign in (any user name), then search a record (`REC-0042`, `REC-0043`, `REC-0044`). A search
  shows a loading overlay for 400 ms, so actions must wait.
- "Open details window" opens a second window with its own WebView (a second page).
- "Simulate a crash" ends the process with exit code 3.
