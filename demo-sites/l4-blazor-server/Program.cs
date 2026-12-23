using DemoBlazorServer;
using DemoBlazorServer.Components;

var builder = WebApplication.CreateBuilder(args);
// Serve _framework/blazor.web.js and app.css from the build output in every environment, not
// only in Development: without this, `dotnet run -c Release` answers 404 for them and the
// page never starts its circuit.
builder.WebHost.UseStaticWebAssets();
builder.Services.AddRazorComponents().AddInteractiveServerComponents();
// one per circuit: who signed in, in this browser tab
builder.Services.AddScoped<DemoSession>();
builder.Services.AddSingleton<DemoData>();

var app = builder.Build();
app.UseAntiforgery();
app.MapStaticAssets();
app.MapGet("/health", () => "ok");
app.MapRazorComponents<App>().AddInteractiveServerRenderMode();
app.Run();
