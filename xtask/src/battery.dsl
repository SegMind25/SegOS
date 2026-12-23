// A battery and a charger for the test machine (`iasl battery.dsl` makes
// battery.aml, which QEMU adds to its tables). It is three quarters
// full.
DefinitionBlock ("battery.aml", "SSDT", 2, "SEGOS", "BATTERY", 1)
{
    Scope (\_SB)
    {
        Device (ADP1)
        {
            Name (_HID, "ACPI0003")
            Method (_PSR) { Return (Zero) }
        }
        Device (BAT0)
        {
            Name (_HID, EisaId ("PNP0C0A"))
            Name (FULL, 4000)
            Name (PBST, Package () { 1, 1500, 0, 14800 })
            Method (_STA) { Return (0x1F) }
            Method (_BIF) { Return (Package () { 0, 41000, FULL, 1, 14800, 400, 200, 10, 10, "HS04", "4242", "LION", "SegOS" }) }
            Method (_BST)
            {
                Local0 = FULL
                PBST [2] = (Local0 * 3) / 4
                Return (PBST)
            }
        }
    }
}
