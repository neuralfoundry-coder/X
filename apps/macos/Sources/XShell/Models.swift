// 코어 뷰 모델의 Swift 거울 (x-viewmodel). 셸은 이것을 그대로 그린다 (07 §8.2).
import Foundation

struct ActionVm: Codable, Hashable { var label: String; var command: String; var argsJson: String }

struct HudVm: Codable {
    var kind: String
    var icon: String
    var text: String
    var action: ActionVm?
    var secondary: ActionVm?
    var durationMs: UInt32
    var progress: Float?
}

struct PaletteMode: Codable, Hashable {
    var mode: String
    var chip: String?
    var argLabel: String?
    var title: String?
}

struct RowVm: Codable, Hashable, Identifiable {
    var id: String
    var icon: String
    var title: String
    var subtitle: String
    var source: String
    var shortcut: String
    var badge: String
    var disabledReason: String?
    var highlight: [[UInt32]]
}

struct SectionVm: Codable, Hashable { var title: String; var rows: [RowVm] }

struct PreviewVm: Codable, Hashable {
    var title: String
    var body: String
    var imagePng: [UInt8]?
    var meta: [[String]]
    var thumbnailPath: String?
    var swatch: String?
}

struct HintVm: Codable, Hashable { var keys: String; var label: String }

struct PaletteVm: Codable {
    var generation: UInt64
    var visible: Bool
    var query: String
    var placeholder: String
    var mode: PaletteMode
    var sections: [SectionVm]
    var selected: UInt32
    var total: UInt32
    var preview: PreviewVm?
    var footer: [HintVm]
    var message: String?
    var actions: [RowVm]?
    var keepOnBlur: Bool
    var onPointerDisplay: Bool
    var handoff: Bool

    var rows: [RowVm] { sections.flatMap { $0.rows } }
}

struct StatusItemVm: Codable, Hashable {
    var id: String
    var style: String
    var icon: String
    var text: String
    var text2: String
    var fraction: Float?
    var series: [Float]
    var level: String
    var tooltip: String
    var command: String
    var argsJson: String
}

/// X 아이콘이 차례로 보일 정보 하나 (FR-MNB-007).
struct CycleVm: Codable, Hashable { var icon: String; var text: String; var name: String?; var tone: String? }

struct StatusItemsVm: Codable { var items: [StatusItemVm]; var mainIcon: String; var mainBadge: String; var mainCycle: [CycleVm]?; var mainCycleMs: Int?; var mainVisible: Bool; var labels: [String: String]? }

struct TileVm: Codable, Hashable, Identifiable {
    var id: String
    var title: String
    var subtitle: String
    var icon: String
    var state: String
    var command: String
    var argsJson: String
    var cols: UInt8
    var rows: UInt8
    var metric: TileMetricVm?
    var jobs: [TileJobVm]?
    var detail: Bool?
}

/// 숫자로 보이는 타일의 값 (FR-MON-041).
struct TileMetricVm: Codable, Hashable { var value: String; var note: String; var fraction: Float?; var series: [Float]?; var accent: UInt8 }

/// 타일에 딸린 작업 하나 (FR-ARC-060).
struct TileJobVm: Codable, Hashable, Identifiable {
    var id: String
    var title: String
    var detail: String
    var fraction: Float?
    var buttons: [ActionVm]
}

struct PanelVm: Codable {
    var visible: Bool
    var tiles: [TileVm]
    var automation: String?
    var query: String?
    var placeholder: String?
    var results: [RowVm]?
    var empty: String?
    /// 더할 수 있는 타일: [ID, 이름].
    var available: [[String]]?
    var asWindow: Bool?
    var focusTile: String?
    var labels: [String: String]?
}

struct ControlVm: Codable, Hashable {
    var kind: String
    var on: Bool?
    var value: AnyCodableValue?
    var min: Double?
    var max: Double?
    var step: Double?
    var unit: String?
    var options: [[String]]?
    var values: [String]?
    var conflict: String?
    var label: String?
    var command: String?
    var argsJson: String?
    var destructive: Bool?
}

/// 숫자 또는 문자열 값.
enum AnyCodableValue: Codable, Hashable {
    case number(Double), string(String)
    init(from decoder: Decoder) throws {
        let c = try decoder.singleValueContainer()
        if let d = try? c.decode(Double.self) { self = .number(d) } else { self = .string(try c.decode(String.self)) }
    }
    func encode(to encoder: Encoder) throws {
        var c = encoder.singleValueContainer()
        switch self { case .number(let d): try c.encode(d); case .string(let s): try c.encode(s) }
    }
    var number: Double { if case .number(let d) = self { return d }; if case .string(let s) = self { return Double(s) ?? 0 }; return 0 }
    var string: String { switch self { case .number(let d): return d == d.rounded() ? String(Int(d)) : String(d); case .string(let s): return s } }
}

struct SettingRowVm: Codable, Hashable {
    var key: String
    var label: String
    var description: String
    var control: ControlVm
    var modified: Bool
    var source: String
    var showKey: Bool
    var disabledReason: String?
    var pro: Bool
    var local: Bool?
    var base: String?
    var error: String?
}

/// 목록의 한 줄과 그 식별자. 정보 줄은 키가 비어 있어 키를 그대로 쓰면 SwiftUI가 모두 같은 줄로 보고
/// 첫 줄을 되풀이해 그린다. 빈 키와 겹치는 키에는 순번을 붙인다.
struct Keyed<T>: Identifiable {
    var id: String
    var row: T
}

func keyed<T>(_ rows: [T], _ key: (T) -> String) -> [Keyed<T>] {
    var seen: [String: Int] = [:]
    return rows.map { r in
        let k = key(r)
        let n = seen[k, default: 0]
        seen[k] = n + 1
        return Keyed(id: k.isEmpty || n > 0 ? "\(k)#\(n)" : k, row: r)
    }
}

struct SettingSectionVm: Codable, Hashable { var title: String; var rows: [SettingRowVm] }
struct NavItemVm: Codable, Hashable, Identifiable { var id: String; var title: String; var icon: String; var badge: String; var groupStart: Bool }
struct AvailabilityVm: Codable, Hashable { var ok: Bool?; var status: String; var reason: String; var remedyLabel: String?; var remedyCommand: String?; var remedyArgs: String? }

struct SettingsPageVm: Codable, Hashable {
    var id: String
    var title: String
    var icon: String?
    var about: String?
    var moduleEnabled: Bool?
    var usage: String
    var sections: [SettingSectionVm]
    var availability: [AvailabilityVm]
    var errors: [String]
    var errorArgs: [String]?
    var errorOpen: String?
    var summary: String?
    var highlight: String?
    var link: String?
}

struct SettingsVm: Codable {
    var visible: Bool
    var nav: [NavItemVm]
    var page: SettingsPageVm
    var search: String
    var searchResults: [RowVm]
    var labels: [String: String]?
}

struct SafeModeModuleVm: Codable, Hashable, Identifiable { var id: String; var title: String; var suspect: Bool; var enabled: Bool }
struct SafeModeVm: Codable {
    var visible: Bool
    var title: String
    var reason: String
    var reverted: [String]
    var modules: [SafeModeModuleVm]
    var revertedLabel: String?
    var suspectLabel: String?
    var note: String?
    var buttons: [DialogButtonVm]?
}

struct DialogButtonVm: Codable, Hashable, Identifiable { var id: String; var label: String; var style: String; var enabled: Bool }

struct DialogVm: Codable {
    var id: String
    var visible: Bool
    var title: String
    var text: String
    var step: [Int]?
    var code: String?
    var prose: Bool?
    var sections: [SettingSectionVm]
    var buttons: [DialogButtonVm]
    var error: String?
    var acceptsDrop: Bool
}

struct CheatRowVm: Codable, Hashable { var keys: String; var title: String; var command: String }
struct CheatGroupVm: Codable, Hashable { var title: String; var rows: [CheatRowVm] }
struct CheatSheetVm: Codable {
    var visible: Bool
    var title: String
    var query: String
    var placeholder: String
    var groups: [CheatGroupVm]
    var empty: String?
}

struct ShellRequest: Codable {
    var request: String
    var url: String?
    var path: String?
    var permission: String?
    var theme: String?
    var line: Int?
}

enum VM {
    static let decoder: JSONDecoder = {
        let d = JSONDecoder()
        d.keyDecodingStrategy = .convertFromSnakeCase
        return d
    }()
    static func decode<T: Decodable>(_ t: T.Type, _ json: String) -> T? {
        do { return try decoder.decode(t, from: Data(json.utf8)) } catch {
            NSLog("X: 뷰 모델 해석 실패 \(T.self): \(error)")
            return nil
        }
    }
    /// TOML 문자열 리터럴.
    static func toml(_ s: String) -> String {
        var out = "\""
        for u in s.unicodeScalars {
            switch u {
            case "\"": out += "\\\""
            case "\\": out += "\\\\"
            case "\n": out += "\\n"
            case "\t": out += "\\t"
            case _ where u.value < 0x20 || u.value == 0x7F: out += String(format: "\\u%04X", u.value)
            default: out.unicodeScalars.append(u)
            }
        }
        return out + "\""
    }
    static func json(_ obj: Any) -> String {
        guard let d = try? JSONSerialization.data(withJSONObject: obj), let s = String(data: d, encoding: .utf8) else { return "{}" }
        return s
    }
}
