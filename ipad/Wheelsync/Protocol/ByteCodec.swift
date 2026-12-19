import Foundation

/// Why a frame could not be decoded (or encoded).
enum CodecError: Error, Equatable {
    case truncated
    case unknownType(UInt16)
    case invalidValue(String)
    case invalidUTF8
    case tooLong(String)
}

/// Little-endian writer for the primitive encodings in PROTOCOL.md §3.1.
struct ByteWriter {
    private(set) var bytes: [UInt8] = []

    mutating func u8(_ value: UInt8) {
        bytes.append(value)
    }

    mutating func bool(_ value: Bool) {
        bytes.append(value ? 1 : 0)
    }

    mutating func u16(_ value: UInt16) {
        bytes.append(UInt8(truncatingIfNeeded: value))
        bytes.append(UInt8(truncatingIfNeeded: value >> 8))
    }

    mutating func u32(_ value: UInt32) {
        for index in 0..<4 {
            bytes.append(UInt8(truncatingIfNeeded: value >> UInt32(index * 8)))
        }
    }

    mutating func u64(_ value: UInt64) {
        for index in 0..<8 {
            bytes.append(UInt8(truncatingIfNeeded: value >> UInt64(index * 8)))
        }
    }

    mutating func f32(_ value: Float) {
        u32(value.bitPattern)
    }

    mutating func f64(_ value: Double) {
        u64(value.bitPattern)
    }

    /// `u16` byte length + UTF-8. Over-long strings are cut at a character boundary.
    mutating func str(_ value: String) {
        var encoded = Array(value.utf8)
        if encoded.count > Int(UInt16.max) {
            var end = Int(UInt16.max)
            // Step back over UTF-8 continuation bytes (0b10xxxxxx).
            while end > 0 && (encoded[end] & 0xC0) == 0x80 {
                end -= 1
            }
            encoded = Array(encoded[0..<end])
        }
        u16(UInt16(encoded.count))
        bytes.append(contentsOf: encoded)
    }

    /// Fixed-size raw bytes (UUIDs). Short input is zero-padded so the layout never shifts.
    mutating func bytes16(_ value: [UInt8]) {
        for index in 0..<16 {
            bytes.append(index < value.count ? value[index] : 0)
        }
    }

    mutating func raw(_ value: [UInt8]) {
        bytes.append(contentsOf: value)
    }

    /// `opt_time`: −1.0 means "none".
    mutating func optTime(_ value: Double?) {
        f64(value ?? -1.0)
    }

    mutating func deck(_ value: DeckID) {
        u8(value.rawValue)
    }

    mutating func count16(_ count: Int, _ what: String) throws {
        guard let value = UInt16(exactly: count) else {
            throw CodecError.tooLong(what)
        }
        u16(value)
    }
}

/// Bounds-checked little-endian reader.
struct ByteReader {
    private let bytes: [UInt8]
    private var position = 0

    init(_ bytes: [UInt8]) {
        self.bytes = bytes
    }

    var remaining: Int {
        return bytes.count - position
    }

    mutating func take(_ count: Int) throws -> ArraySlice<UInt8> {
        guard count >= 0, count <= remaining else {
            throw CodecError.truncated
        }
        let slice = bytes[position..<(position + count)]
        position += count
        return slice
    }

    mutating func u8() throws -> UInt8 {
        guard remaining >= 1 else {
            throw CodecError.truncated
        }
        let value = bytes[position]
        position += 1
        return value
    }

    mutating func bool() throws -> Bool {
        switch try u8() {
        case 0: return false
        case 1: return true
        default: throw CodecError.invalidValue("bool")
        }
    }

    mutating func u16() throws -> UInt16 {
        var value: UInt16 = 0
        for (index, byte) in try take(2).enumerated() {
            value |= UInt16(byte) << UInt16(index * 8)
        }
        return value
    }

    mutating func u32() throws -> UInt32 {
        var value: UInt32 = 0
        for (index, byte) in try take(4).enumerated() {
            value |= UInt32(byte) << UInt32(index * 8)
        }
        return value
    }

    mutating func u64() throws -> UInt64 {
        var value: UInt64 = 0
        for (index, byte) in try take(8).enumerated() {
            value |= UInt64(byte) << UInt64(index * 8)
        }
        return value
    }

    /// Non-finite values never carry meaning in the protocol. They are read as 0 so that they
    /// can't reach drawing code.
    mutating func f32() throws -> Float {
        let value = Float(bitPattern: try u32())
        return value.isFinite ? value : 0
    }

    /// Every `f64` in the protocol is a time in seconds. Non-finite and absurd values (over 30 years)
    /// are read as 0, so converting a position to a bin or beat index can never overflow.
    mutating func f64() throws -> Double {
        let value = Double(bitPattern: try u64())
        return abs(value) < 1e9 ? value : 0
    }

    mutating func str() throws -> String {
        let count = Int(try u16())
        let slice = try take(count)
        guard let value = String(bytes: slice, encoding: .utf8) else {
            throw CodecError.invalidUTF8
        }
        return value
    }

    mutating func bytes16() throws -> [UInt8] {
        return Array(try take(16))
    }

    mutating func optTime() throws -> Double? {
        let value = Double(bitPattern: try u64())
        return (value >= 0 && value < 1e9) ? value : nil
    }

    mutating func deck() throws -> DeckID {
        return try wireEnum(DeckID.self, "deck")
    }

    mutating func wireEnum<T: RawRepresentable>(_ type: T.Type, _ name: String) throws -> T
    where T.RawValue == UInt8 {
        guard let value = T(rawValue: try u8()) else {
            throw CodecError.invalidValue(name)
        }
        return value
    }
}
