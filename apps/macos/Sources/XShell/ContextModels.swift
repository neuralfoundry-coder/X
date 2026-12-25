// 자동화 창의 뷰 모델 (x-viewmodel context.rs의 거울).
import Foundation

struct ChoiceVm: Codable, Hashable, Identifiable { var id: String; var label: String; var detail: String; var enabled: Bool }

struct OpVm: Codable, Hashable {
    var label: String
    var op: String
    var id: String
    var destructive: Bool
    var confirm: String
    var prompt: String
}

struct ContextVm: Codable {
    var visible: Bool
    var title: String
    var tabs: [ChoiceVm]
    var tab: String
    var banner: String?
    var message: String?
    var buttons: [OpVm]
    var cancelLabel: String
    var empty: String?
    var rules: [RuleRowVm]
    var profiles: [ProfileRowVm]
    var editor: RuleEditorVm?
    var log: RuleLogVm?
    var simulator: SimulatorVm?
    var gallery: [TemplateVm]
}

/// 창을 닫을 때는 이 칸만 온다.
struct ContextVisibility: Codable { var visible: Bool }

struct RuleRowVm: Codable, Identifiable {
    var id: String
    var name: String
    var kind: String
    var state: String
    var stateLabel: String
    var reason: String?
    var enabled: Bool
    var condition: String
    var actions: [String]
    var lastRun: String
    var buttons: [OpVm]
    var accessibility: String
}

struct ProfileRowVm: Codable, Identifiable {
    var id: String
    var name: String
    var active: Bool
    var stateLabel: String
    var reason: String?
    var settings: [String]
    var buttons: [OpVm]
}

struct ConditionVm: Codable {
    var key: String
    var label: String
    var text: String
    var asText: Bool
    var canUseCards: Bool
    var toggleLabel: String
    var join: String
    var joins: [ChoiceVm]
    var cards: [CardVm]
    var addLabel: String
    var error: String?
}

struct CardVm: Codable {
    var signal: String
    var signalLabel: String
    var current: String
    var op: String
    var ops: [ChoiceVm]
    var value: String
    var hasValue: Bool
    var suggestions: [ChoiceVm]
    var negated: Bool
    var negateLabel: String
}

struct ActionEditVm: Codable {
    var run: String
    var title: String
    var reason: String?
    var args: [ArgEditVm]
    var onExit: String
    var exits: [ChoiceVm]
    var notes: [String]
}

struct ArgEditVm: Codable {
    var name: String
    var label: String
    var control: String
    var value: String
    var placeholder: String
    var options: [ChoiceVm]
    var required: Bool
    var error: String?
}

struct FieldVm: Codable {
    var key: String
    var label: String
    var control: String
    var value: String
    var options: [ChoiceVm]
    var error: String?
}

struct RuleEditorVm: Codable {
    var title: String
    var fields: [FieldVm]
    var conditions: [ConditionVm]
    var actionsLabel: String
    var actions: [ActionEditVm]
    var exitsLabel: String
    var exits: [ActionEditVm]?
    var signals: [ChoiceVm]
    var commands: [ChoiceVm]
    var addActionLabel: String
    var nameLayout: OpVm
    var warnings: [String]
    var errors: [String]
    var canSave: Bool
    var saveLabel: String
    var cancelLabel: String
}

struct RuleLogVm: Codable {
    var rule: String
    var rules: [ChoiceVm]
    var event: String
    var events: [ChoiceVm]
    var items: [LogItemVm]
}

struct LogItemVm: Codable, Identifiable {
    var id: String
    var time: String
    var title: String
    var status: String
    var summary: String
    var details: [String]
}

struct SimulatorVm: Codable { var signals: [SimSignalVm]; var rules: [SimRuleVm] }

struct SimSignalVm: Codable, Identifiable {
    var id: String
    var label: String
    var current: String
    var available: Bool
    var value: String
    var isVirtual: Bool
    var options: [ChoiceVm]
}

struct SimRuleVm: Codable, Identifiable {
    var id: String
    var name: String
    var result: String
    var resultLabel: String
    var outcome: String
    var runs: Bool
    var parts: [SimPartVm]
}

struct SimPartVm: Codable { var depth: Int; var text: String; var result: String; var resultLabel: String; var current: String }

struct TemplateVm: Codable, Identifiable {
    var id: String
    var title: String
    var description: String
    var enabled: Bool
    var reason: String?
    var slots: [FieldVm]
    var addLabel: String
}

struct OverrideVm: Codable {
    var title: String
    var message: String
    var key: String
    var tomlValue: String
    var choices: [ChoiceVm]
    var cancelLabel: String
}
