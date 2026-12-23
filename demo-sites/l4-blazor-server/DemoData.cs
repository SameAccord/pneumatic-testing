namespace DemoBlazorServer;

/// <summary>Made-up orders, the same on every start.</summary>
public sealed class DemoData
{
    static readonly string[] Customers =
    [
        "Bluebird Bakery", "Cedar Hardware", "Maple Books", "Harbor Florist", "Summit Cycles",
        "Willow Tea Room", "Lantern Toys", "Pebble Pottery", "Juniper Outfitters", "Copper Kettle",
    ];
    static readonly string[] Statuses = ["Open", "Packed", "Shipped", "Delivered"];

    public IReadOnlyList<Order> Orders { get; }

    public DemoData()
    {
        var list = new List<Order>();
        for (var i = 0; i < 200; i++)
        {
            var qty = i * 7 % 12 + 1;
            list.Add(new Order(
                $"ORD-{3000 + i}",
                Customers[i % Customers.Length],
                Statuses[i * 3 % Statuses.Length],
                qty,
                Math.Round(qty * (4.25m + i % 9), 2),
                new DateOnly(2026, 1, 1).AddDays(i * 37 % 300)));
        }
        Orders = list;
    }
}

public sealed record Order(string Id, string Customer, string Status, int Qty, decimal Total, DateOnly Placed);

/// <summary>Per circuit: the signed-in user and the requests sent from the wizard.</summary>
public sealed class DemoSession
{
    public string? User { get; set; }
    public int Requests { get; set; }
}
