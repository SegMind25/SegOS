// What the interpreter is tried on: `iasl check.dsl` makes check.aml.
// ACPICA's own (`acpiexec -b "evaluate \TEST" check.aml`) has 0 for TEST,
// which is the number of the first check that fails otherwise.
DefinitionBlock ("check.aml", "DSDT", 2, "SEGOS", "CHECK", 1)
{
    Name (NUM, 5)
    Name (TXT, "abc")
    Name (BYT, Buffer (4) { 1, 2, 3, 4 })
    Name (LST, Package () { 10, 20, "thirty", Package () { 41, 42 } })
    Method (ADDS, 2) { Return (Arg0 + Arg1) }
    Method (FACT, 1) { If (Arg0 <= 1) { Return (1) } Return (Arg0 * FACT (Arg0 - 1)) }
    Method (PUTS, 1) { Arg0 = 77 }
    Method (LOOP) { While (One) { } }
    Method (DEEP) { Return (DEEP ()) }
    Mutex (MTX, 0)

    OperationRegion (MEM, SystemMemory, 0x1000, 0x40)
    Field (MEM, ByteAcc, NoLock, Preserve)
    {
        LOW4, 4, HIG4, 4, SPAN, 12, , 4, WORD, 16, BIGF, 96,
        Offset (0x20), INDX, 8, DATA, 8
    }
    Field (MEM, DWordAcc, NoLock, WriteAsOnes) { Offset (0x30), DWFL, 9 }
    IndexField (INDX, DATA, ByteAcc, NoLock, Preserve) { Offset (3), IDXA, 8, IDXB, 16 }

    Method (TEST, 0, Serialized)
    {
        If (ADDS (2, 3) != 5) { Return (1) }
        If (FACT (10) != 3628800) { Return (2) }
        // Loops
        Local0 = 0
        Local1 = 0
        While (Local0 < 10)
        {
            Local0++
            If (Local0 == 3) { Continue }
            If (Local0 == 8) { Break }
            Local1 += Local0
        }
        If (Local1 != 25) { Return (3) }
        // Arithmetic
        Divide (17, 5, Local2, Local3)
        If (Local2 != 2 || Local3 != 3) { Return (4) }
        If ((17 % 5) != 2 || (1 << 40) != 0x10000000000) { Return (5) }
        If (FindSetLeftBit (0x90) != 8 || FindSetRightBit (0x90) != 5) { Return (6) }
        If (~0 != 0xFFFFFFFFFFFFFFFF || (6 ^ 3) != 5) { Return (7) }
        // Strings and buffers
        If (Concatenate (TXT, "def") != "abcdef") { Return (8) }
        If (SizeOf (TXT) != 3 || SizeOf (BYT) != 4 || SizeOf (LST) != 4) { Return (9) }
        If (ToInteger ("0x1F") != 31 || ToInteger ("42") != 42) { Return (10) }
        If (ToString (Buffer () { 0x68, 0x69, 0, 1 }) != "hi") { Return (11) }
        If (Mid ("SegOS", 3, 2) != "OS") { Return (12) }
        If (ToDecimalString (255) != "255") { Return (13) }
        // Packages and references
        If (DerefOf (LST [1]) != 20) { Return (14) }
        If (DerefOf (DerefOf (LST [3]) [1]) != 42) { Return (15) }
        LST [1] = 21
        If (DerefOf (LST [1]) != 21) { Return (16) }
        BYT [2] = 9
        If (DerefOf (BYT [2]) != 9) { Return (17) }
        PUTS (RefOf (NUM))
        If (NUM != 77) { Return (18) }
        If (Match (LST, MEQ, 10, MTR, 0, 0) != 0) { Return (19) }
        // Fields in a buffer
        Local4 = Buffer (8) { 0, 0, 0x34, 0x12, 0xF0, 0, 0, 0 }
        CreateWordField (Local4, 2, WRDF)
        CreateField (Local4, 36, 4, NIBF)
        CreateBitField (Local4, 0, BITF)
        If (WRDF != 0x1234 || ToInteger (NIBF) != 15) { Return (20) }
        WRDF = 0x5678
        BITF = 1
        If (DerefOf (Local4 [2]) != 0x78 || DerefOf (Local4 [0]) != 1) { Return (21) }
        // Conditional reference, objects' types, locks
        If (CondRefOf (NONE, Local5)) { Return (22) }
        If (!CondRefOf (NUM, Local5)) { Return (23) }
        If (DerefOf (Local5) != 77) { Return (24) }
        If (ObjectType (NUM) != 1 || ObjectType (TXT) != 2) { Return (25) }
        If (Acquire (MTX, 0xFFFF)) { Return (26) }
        Release (MTX)
        Switch (NUM) { Case (77) { Local6 = 1 } Default { Local6 = 2 } }
        If (Local6 != 1) { Return (27) }
        Return (0)
    }
    External (NONE)

    // Registers
    Method (REGS, 0, Serialized)
    {
        LOW4 = 0xA
        HIG4 = 0x5
        SPAN = 0xBCD
        WORD = 0x1234
        If (LOW4 != 0xA || HIG4 != 5 || SPAN != 0xBCD || WORD != 0x1234) { Return (1) }
        BIGF = Buffer (12) { 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12 }
        If (DerefOf (BIGF [11]) != 12) { Return (2) }
        Return (0)
    }

    Scope (\_SB)
    {
        Device (AC)
        {
            Name (_HID, "ACPI0003")
            Method (_PSR) { Return (One) }
        }
        Device (EC0)
        {
            Name (_HID, EisaId ("PNP0C09"))
            Name (OKEC, 0)
            Method (_REG, 2) { If (Arg0 == 3) { OKEC = Arg1 } }
            OperationRegion (ERAM, EmbeddedControl, 0, 0xFF)
            Field (ERAM, ByteAcc, Lock, Preserve) { Offset (0x10), BCAP, 16, BRAT, 16, BVOL, 16, BSTS, 8 }
        }
        Device (BAT0)
        {
            Name (_HID, EisaId ("PNP0C0A"))
            Name (_UID, 1)
            Name (FULL, 4000)
            Name (PBST, Package () { 0, 0, 0, 0 })
            Method (_STA) { If (^^EC0.OKEC) { Return (0x1F) } Return (0x0F) }
            Method (_BIF) { Return (Package () { 1, 4400, FULL, 1, 14800, 400, 200, 10, 10, "SEG1", "123", "LION", "SegOS" }) }
            Method (_BST)
            {
                PBST [0] = ^^EC0.BSTS
                PBST [1] = ^^EC0.BRAT
                PBST [2] = ^^EC0.BCAP
                PBST [3] = ^^EC0.BVOL
                Return (PBST)
            }
        }
        Device (BAT1)
        {
            Name (_HID, EisaId ("PNP0C0A"))
            Name (_STA, 0)
        }
    }
}
