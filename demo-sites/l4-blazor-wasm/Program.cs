using DemoBlazorWasm;
using Microsoft.AspNetCore.Components.Web;
using Microsoft.AspNetCore.Components.WebAssembly.Hosting;

var builder = WebAssemblyHostBuilder.CreateDefault(args);
builder.RootComponents.Add<App>("#app");
builder.RootComponents.Add<HeadOutlet>("head::after");
builder.Services.AddSingleton<DemoSession>();
await builder.Build().RunAsync();

namespace DemoBlazorWasm
{
    /// <summary>Who signed in, for this page load.</summary>
    public sealed class DemoSession
    {
        public string? User { get; set; }
    }

    public sealed record Order(string Id, string Customer, int Qty, decimal Total);

    /// <summary>Made-up orders, built in the browser.</summary>
    public static class DemoData
    {
        static readonly string[] Customers =
        [
            "Bluebird Bakery", "Cedar Hardware", "Maple Books", "Harbor Florist", "Summit Cycles",
            "Willow Tea Room", "Lantern Toys", "Pebble Pottery",
        ];

        public static IReadOnlyList<Order> Orders { get; } = Enumerable.Range(0, 60)
            .Select(i => new Order($"ORD-{4000 + i}", Customers[i % Customers.Length], i * 5 % 9 + 1,
                Math.Round((i * 5 % 9 + 1) * (3.5m + i % 7), 2)))
            .ToList();
    }
}
