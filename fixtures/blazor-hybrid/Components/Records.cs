namespace PneumaticHybridFixture.Components;

/// Synthetic records, the same ones the web fixture (src/fixture.rs) knows.
public record Rec(string Id, string Name, string Dob, string Visit, string Amount);

public static class Records
{
    public static readonly Rec[] All =
    [
        new("REC-0042", "Example, Alice", "1984-03-12", "02/20/2026", "$412.50"),
        new("REC-0043", "Sample, Bruno", "1979-11-02", "02/03/2026", "$12.70"),
        new("REC-0044", "Demo, Chandra", "1991-07-25", "01/15/2026", "$98.00"),
    ];

    public static Rec? Find(string id) =>
        All.FirstOrDefault(r => string.Equals(r.Id, id.Trim(), StringComparison.OrdinalIgnoreCase));
}
