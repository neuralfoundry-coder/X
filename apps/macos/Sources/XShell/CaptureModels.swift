// 캡처 뷰 모델의 Swift 거울 (x-viewmodel/src/capture*.rs).
import Foundation

struct CaptureRectVm: Codable, Hashable {
    var x: Double, y: Double, w: Double, h: Double
    var cg: CGRect { CGRect(x: x, y: y, width: w, height: h) }
}

struct FrameRef: Codable, Hashable { var id: UInt64; var w: UInt32; var h: UInt32 }

struct ButtonVm: Codable, Hashable, Identifiable {
    var id: String
    var icon: String
    var label: String
    var on: Bool
    /// 있으면 비활성. 내용은 이유(빈 값일 수 있다).
    var disabled: String?
}

struct OverlayDisplayVm: Codable { var id: String; var frame: CaptureRectVm; var image: FrameRef? }
struct OverlayVm: Codable {
    var visible: Bool
    var session: UInt64
    var `init`: String
    var displays: [OverlayDisplayVm]
    var freeze: Bool
    var hint: String?
    var toolbar: [ButtonVm]
    var ratios: [String]
}

struct LoupeVm: Codable {
    var x: Double, y: Double
    var side: Int, zoom: Int
    var pixels: [UInt8]
    var position: String
    var color: String
    var swatch: [UInt8]
}

struct RulerVm: Codable { var from: [Double]; var to: [Double]; var label: String; var guides: [[[Double]]] }

struct SelectState: Decodable {
    var mode: String
    var rect: CaptureRectVm?
    var highlight: CaptureRectVm?
    var size: String
    var sizeAt: [Double]
    var handles: [[Double]]
    var toolbar: Bool
    var toolbarAt: [Double]
    var crosshair: [Double]
    var loupe: LoupeVm?
    var ruler: RulerVm?
    var ratio: Int
    var copyColor: String?
    // outcome은 해석하지 않고 원문 그대로 코어에 돌려준다.
}

struct CountdownVm: Codable { var visible: Bool; var seconds: UInt32; var area: CaptureRectVm }

struct ThumbVm: Codable, Identifiable { var id: Int64; var image: FrameRef; var label: String; var buttons: [ButtonVm]; var file: String? }
struct ThumbsVm: Codable { var corner: String; var items: [ThumbVm] }

struct PinVm: Codable, Identifiable {
    var id: Int64
    var image: FrameRef
    var frame: CaptureRectVm
    var opacity: Double
    var clickThrough: Bool
    var label: String
    var menu: [ButtonVm]
}
struct PinsVm: Codable { var items: [PinVm] }

/// `{"M":[x,y]}`, `{"C":[…]}`, `"Z"`
enum PathCmd: Decodable {
    case move(CGPoint), line(CGPoint), curve(CGPoint, CGPoint, CGPoint), close
    init(from decoder: Decoder) throws {
        if let s = try? decoder.singleValueContainer().decode(String.self), s == "Z" { self = .close; return }
        let m = try decoder.singleValueContainer().decode([String: [Double]].self)
        guard let (k, v) = m.first, v.count == (k == "C" ? 6 : 2) else {
            throw DecodingError.dataCorrupted(.init(codingPath: decoder.codingPath, debugDescription: "PathCmd"))
        }
        let p = stride(from: 0, to: v.count, by: 2).map { CGPoint(x: v[$0], y: v[$0 + 1]) }
        switch k {
        case "M": self = .move(p[0])
        case "L": self = .line(p[0])
        default: self = .curve(p[0], p[1], p[2])
        }
    }
}

struct PrimVm: Decodable {
    var op: String
    var cmds: [PathCmd]?
    var fill: [UInt8]?
    var stroke: [UInt8]?
    var width: Double?
    var multiply: Bool?
    var x: Double?, y: Double?
    var text: String?
    var font: String?
    var size: Double?
    var bold: Bool?
    var color: [UInt8]?
    var rect: CaptureRectVm?
    var image: FrameRef?
}

struct SuggestionVm: Codable, Identifiable { var id: UInt32; var rect: CaptureRectVm; var label: String }
struct TextInputVm: Codable {
    var token: UInt64
    var x: Double, y: Double
    var text: String
    var font: String
    var size: Double
    var bold: Bool
    var color: [UInt8]
}

struct CaptureEditorVm: Decodable {
    var visible: Bool
    var title: String
    var image: FrameRef
    var crop: CaptureRectVm
    var prims: [PrimVm]
    var selection: CaptureRectVm?
    var handles: [[Double]]
    var cropDraft: CaptureRectVm?
    var tools: [ButtonVm]
    var colors: [[UInt8]]
    var color: [UInt8]
    var width: Double
    var widthRange: [Double]
    var widthLabel: String
    var options: [ButtonVm]
    var fonts: [String]
    var font: String
    var actions: [ButtonVm]
    var status: String
    var suggestions: [SuggestionVm]
    var suggestionLabel: String?
    var acceptAll: String
    var textInput: TextInputVm?
}

struct RecordVm: Codable {
    var phase: String
    var area: CaptureRectVm
    var showBorder: Bool
    var toggles: [ButtonVm]
    var start: String
    var cancel: String
    var paused: Bool
    var path: String
    var durationMs: UInt64
    var startMs: UInt64
    var endMs: UInt64
    var save: String
    var discard: String
    var rangeLabel: String
}

struct ScrollVm: Codable { var visible: Bool; var area: CaptureRectVm; var text: String; var stop: String }
struct PermissionVm: Codable { var visible: Bool; var title: String; var body: String; var buttons: [ButtonVm] }
struct CodeVm: Codable { var visible: Bool; var text: String; var buttons: [ButtonVm] }

struct HistoryItemVm: Codable, Identifiable {
    var id: Int64
    var image: FrameRef?
    var title: String
    var subtitle: String
    var kept: Bool
    var menu: [ButtonVm]
}
struct HistoryVm: Codable {
    var visible: Bool
    var title: String
    var query: String
    var placeholder: String
    var items: [HistoryItemVm]
    var apps: [[String]]
    var modes: [[String]]
    var dates: [[String]]
    var app: String
    var mode: String
    var date: String
    var message: String?
    var more: Bool
}
