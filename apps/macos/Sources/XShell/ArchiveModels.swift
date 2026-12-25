// 압축 화면의 뷰 모델 거울 (x-viewmodel/archive.rs).
import Foundation

struct OptionVm: Codable, Hashable { var value: String; var label: String; var detail: [String] }

struct ArchiveFieldVm: Codable, Hashable, Identifiable {
    var id: String
    var kind: String
    var label: String
    var value: String
    var options: [OptionVm]
    var live: Bool
}

struct ArchiveButtonVm: Codable, Hashable, Identifiable { var id: String; var label: String; var `default`: Bool; var cancel: Bool }

struct ArchiveDialogVm: Codable {
    var id: UInt64
    var visible: Bool
    var title: String
    var message: String
    var error: String
    var fields: [ArchiveFieldVm]
    var buttons: [ArchiveButtonVm]
}

struct PickVm: Codable {
    var id: UInt64
    var folder: Bool
    var title: String
    var button: String
    var start: String
    var recent: [String]
    var recentLabel: String
}

struct JobVm: Codable, Identifiable {
    var id: String
    var icon: String
    var title: String
    var detail: String
    var fraction: Float?
    var running: Bool
    var buttons: [ActionVm]
    var notes: [String]
}

struct JobsVm: Codable { var show: Bool; var title: String; var empty: String; var jobs: [JobVm] }

struct ColumnVm: Codable, Hashable { var id: String; var label: String }

struct EntryRowVm: Codable, Hashable {
    var path: String
    var name: String
    var icon: String
    var depth: UInt32
    var dir: Bool
    var expanded: Bool
    var size: String
    var packed: String
    var modified: String
    var encrypted: Bool
    var warning: String
}

struct EntryPreviewVm: Codable, Hashable {
    var path: String
    var title: String
    var text: String
    var rgba: String
    var width: Int
    var height: Int
    var note: String
}

struct BrowserVm: Codable {
    var id: UInt64
    var visible: Bool
    var title: String
    var notice: String
    var search: String
    var searchLabel: String
    var columns: [ColumnVm]
    var sort: String
    var descending: Bool
    var total: Int
    var offset: Int
    var rows: [EntryRowVm]
    var status: String
    var encodings: [OptionVm]
    var encoding: String
    var encodingLabel: String
    var preview: EntryPreviewVm?
    var extractSelected: String
    var extractAll: String
}

struct PromiseVm: Codable { var token: UInt64; var ok: Bool }
