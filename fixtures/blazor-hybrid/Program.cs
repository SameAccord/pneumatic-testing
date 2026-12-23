using Microsoft.AspNetCore.Components.WebView.WindowsForms;
using Microsoft.Extensions.DependencyInjection;

namespace PneumaticHybridFixture;

static class Program
{
    [STAThread]
    static void Main()
    {
        ApplicationConfiguration.Initialize();
        Application.Run(new MainForm());
    }

    internal static IServiceProvider Services()
    {
        var services = new ServiceCollection();
        services.AddWindowsFormsBlazorWebView();
        return services.BuildServiceProvider();
    }
}

/// The main window: one BlazorWebView showing the record search screen.
public class MainForm : Form
{
    public MainForm()
    {
        Text = "Pneumatic Hybrid Fixture";
        Width = 1000;
        Height = 720;
        var view = new BlazorWebView
        {
            Dock = DockStyle.Fill,
            HostPage = Path.Combine("wwwroot", "index.html"),
            Services = Program.Services(),
        };
        view.RootComponents.Add<Components.Main>("#app");
        Controls.Add(view);
        Windows.Owner = this;
    }
}

/// A second window with its own BlazorWebView (a second page target for the driver).
public class DetailsForm : Form
{
    public DetailsForm(string recordId)
    {
        Text = $"Record {recordId}";
        Width = 600;
        Height = 400;
        var view = new BlazorWebView
        {
            Dock = DockStyle.Fill,
            HostPage = Path.Combine("wwwroot", "details.html"),
            Services = Program.Services(),
        };
        view.RootComponents.Add<Components.Details>(
            "#app",
            new Dictionary<string, object?> { ["RecordId"] = recordId });
        Controls.Add(view);
    }
}

/// Lets components open windows and exit, on the UI thread.
public static class Windows
{
    public static Form? Owner;

    public static void OpenDetails(string recordId) =>
        Owner?.BeginInvoke(() => new DetailsForm(recordId).Show());

    /// Simulates a crash: the process ends with exit code 3.
    public static void Crash() => Environment.Exit(3);
}
