// 의미 아이콘 이름 → SF Symbols (05 §2 아이콘).
import AppKit

enum Icons {
    static let map: [String: String] = [
        "icon.app": "app",
        "icon.command": "command",
        "icon.command.undo": "arrow.uturn.backward",
        "icon.window": "macwindow",
        "icon.window.snap-left": "rectangle.lefthalf.filled",
        "icon.window.snap-right": "rectangle.righthalf.filled",
        "icon.window.snap-top": "rectangle.tophalf.filled",
        "icon.window.snap-bottom": "rectangle.bottomhalf.filled",
        "icon.window.maximize": "arrow.up.left.and.arrow.down.right",
        "icon.window.center": "rectangle.center.inset.filled",
        "icon.window.restore": "arrow.uturn.backward.square",
        "icon.window.display": "display.2",
        "icon.window.quarter": "square.grid.2x2",
        "icon.window.third": "rectangle.split.3x1",
        "icon.window.left-half": "rectangle.lefthalf.filled",
        "icon.window.right-half": "rectangle.righthalf.filled",
        "icon.window.top-half": "rectangle.tophalf.filled",
        "icon.window.bottom-half": "rectangle.bottomhalf.filled",
        "icon.window.top-left": "arrow.up.left",
        "icon.window.top-right": "arrow.up.right",
        "icon.window.bottom-left": "arrow.down.left",
        "icon.window.bottom-right": "arrow.down.right",
        "icon.window.align": "rectangle.grid.2x2",
        "icon.window.align.grid": "rectangle.grid.2x2",
        "icon.window.align.columns": "rectangle.split.3x1",
        "icon.window.align.rows": "rectangle.split.1x2",
        "icon.window.align.stack": "square.stack",
        "icon.window.align.restore": "arrow.uturn.backward",
        "icon.window.align.by-app": "square.stack.3d.up",
        "icon.window.align.next-display": "display.2",
        "icon.window.focus": "macwindow",
        "icon.window.zone": "rectangle.3.group",
        "icon.window.layout-save": "square.and.arrow.down",
        "icon.window.layout-apply": "macwindow.on.rectangle",
        "icon.window.radial": "circle.grid.cross",
        "icon.power": "bolt",
        "icon.power.awake": "cup.and.saucer.fill",
        "icon.power.battery": "battery.75percent",
        "icon.power.battery.0": "battery.0percent",
        "icon.power.battery.25": "battery.25percent",
        "icon.power.battery.50": "battery.50percent",
        "icon.power.battery.75": "battery.75percent",
        "icon.power.battery.100": "battery.100percent",
        "icon.power.battery.charging": "battery.100percent.bolt",
        "icon.power.energy": "gauge.with.dots.needle.50percent",
        "icon.power.charge": "bolt.batteryblock",
        "icon.menubar": "menubar.rectangle",
        "icon.input": "computermouse",
        "icon.input.scroll": "scroll",
        "icon.input.pointer": "cursorarrow.motionlines",
        "icon.monitor": "gauge.with.dots.needle.33percent",
        "icon.monitor.cpu": "cpu",
        "icon.monitor.memory": "memorychip",
        "icon.monitor.network": "network",
        "icon.monitor.disk": "internaldrive",
        "icon.monitor.gpu": "square.stack.3d.up",
        "icon.monitor.battery": "battery.75percent",
        "icon.monitor.temperature": "thermometer.medium",
        "icon.monitor.fan": "fan",
        "icon.monitor.power": "bolt.circle",
        "icon.monitor.process": "list.bullet.rectangle",
        "icon.monitor.files": "doc.text.magnifyingglass",
        "icon.folder": "folder",
        "icon.monitor.history": "chart.xyaxis.line",
        "icon.monitor.alert": "bell",
        "icon.monitor.runner": "hare",
        "icon.monitor.receipt": "receipt",
        "icon.power.awake-off": "cup.and.saucer",
        "icon.power.charge-limit": "battery.75percent",
        "icon.power.charge-full": "battery.100percent.bolt",
        "icon.power.charge-reset": "arrow.uturn.backward",
        "icon.launcher": "magnifyingglass",
        "icon.launcher.clipboard": "doc.on.clipboard",
        "icon.launcher.calculator": "function",
        "icon.launcher.file": "doc",
        "icon.launcher.folder": "folder",
        "icon.launcher.web": "globe",
        "icon.archive": "doc.zipper",
        "icon.archive.extract": "arrow.down.doc",
        "icon.archive.create": "archivebox",
        "icon.archive.lock": "lock",
        "icon.archive.link": "arrow.up.right.square",
        "icon.launcher.actions": "ellipsis.circle",
        "icon.launcher.app": "app",
        "icon.launcher.calc": "function",
        "icon.launcher.clip-image": "photo",
        "icon.launcher.clip-text": "text.alignleft",
        "icon.launcher.close": "xmark",
        "icon.launcher.color": "paintpalette",
        "icon.launcher.link": "link",
        "icon.launcher.lock": "lock",
        "icon.launcher.logout": "rectangle.portrait.and.arrow.right",
        "icon.launcher.mute": "speaker.slash",
        "icon.launcher.open": "arrow.up.forward.app",
        "icon.launcher.palette": "magnifyingglass",
        "icon.launcher.paste": "doc.on.clipboard.fill",
        "icon.launcher.pause": "pause.circle",
        "icon.launcher.power": "power",
        "icon.launcher.refresh": "arrow.triangle.2.circlepath",
        "icon.launcher.restart": "arrow.clockwise",
        "icon.launcher.sleep": "moon",
        "icon.launcher.snippet": "text.badge.plus",
        "icon.launcher.trash": "trash",
        "icon.launcher.window": "macwindow",
        "icon.module.capture": "camera.viewfinder",
        "icon.capture": "camera.viewfinder",
        "icon.capture.area": "rectangle.dashed",
        "icon.capture.window": "macwindow",
        "icon.capture.screen": "display",
        "icon.capture.repeat": "arrow.clockwise.square",
        "icon.capture.scroll": "arrow.up.and.down.text.horizontal",
        "icon.capture.record": "record.circle",
        "icon.capture.pause": "pause.circle",
        "icon.capture.stop": "stop.circle",
        "icon.capture.text": "text.viewfinder",
        "icon.capture.color": "eyedropper",
        "icon.capture.ruler": "ruler",
        "icon.capture.pin": "pin",
        "icon.capture.pin-off": "pin.slash",
        "icon.capture.click-through": "cursorarrow.slash",
        "icon.capture.original-size": "1.magnifyingglass",
        "icon.capture.copy": "doc.on.doc",
        "icon.capture.edit": "pencil.tip.crop.circle",
        "icon.capture.save": "square.and.arrow.down",
        "icon.capture.reveal": "folder",
        "icon.capture.upload": "icloud.and.arrow.up",
        "icon.capture.history": "clock.arrow.circlepath",
        "icon.capture.keep": "star.fill",
        "icon.capture.close": "xmark",
        "icon.capture.audio": "speaker.wave.2",
        "icon.capture.microphone": "mic",
        "icon.capture.gif": "photo.stack",
        "icon.capture.webcam": "web.camera",
        "icon.capture.clicks": "cursorarrow.click",
        "icon.capture.keys": "keyboard",
        "icon.capture.fill": "square.fill",
        "icon.capture.bold": "bold",
        "icon.capture.redact": "rectangle.fill",
        "icon.capture.pixelate": "square.grid.3x3.fill",
        "icon.capture.blur": "drop.halffull",
        "icon.capture.minus": "minus",
        "icon.capture.plus": "plus",
        "icon.capture.alpha": "textformat.abc",
        "icon.capture.front": "square.3.layers.3d.top.filled",
        "icon.capture.back": "square.3.layers.3d.bottom.filled",
        "icon.capture.duplicate": "plus.square.on.square",
        "icon.capture.redo": "arrow.uturn.forward",
        "icon.capture.tool.select": "cursorarrow",
        "icon.capture.tool.arrow": "arrow.up.right",
        "icon.capture.tool.line": "line.diagonal",
        "icon.capture.tool.rect": "rectangle",
        "icon.capture.tool.ellipse": "circle",
        "icon.capture.tool.text": "textformat",
        "icon.capture.tool.bubble": "bubble.left",
        "icon.capture.tool.step": "1.circle",
        "icon.capture.tool.redact": "eye.slash",
        "icon.capture.tool.pen": "pencil.tip",
        "icon.capture.tool.highlighter": "highlighter",
        "icon.capture.tool.crop": "crop",
        "icon.settings": "gearshape",
        "icon.settings.permissions": "hand.raised",
        "icon.settings.keymap": "keyboard",
        "icon.settings.extensions": "puzzlepiece.extension",
        "icon.settings.sync": "arrow.triangle.2.circlepath",
        "icon.settings.updates": "arrow.down.circle",
        "icon.settings.license": "key",
        "icon.settings.storage": "internaldrive",
        "icon.settings.diagnostics": "stethoscope",
        "icon.settings.receipt": "chart.bar",
        "icon.settings.about": "info.circle",
        "icon.context": "wand.and.stars",
        "icon.context.profile": "person.crop.rectangle.stack",
        "icon.context.rule": "arrow.triangle.branch",
        "icon.context.log": "list.bullet.rectangle",
        "icon.context.simulator": "flask",
        "icon.context.gallery": "square.grid.2x2",
        "icon.system.lock": "lock",
        "icon.system.sleep": "moon",
        "icon.system.mute": "speaker.slash",
        "icon.system.restart": "arrow.clockwise",
        "icon.system.shutdown": "power",
        "icon.system.logout": "rectangle.portrait.and.arrow.right",
        "icon.system.trash": "trash",
        "icon.warning": "exclamationmark.triangle",
        "icon.error": "xmark.octagon",
        "icon.success": "checkmark.circle",
        "icon.info": "info.circle",
    ]

    private static var cache: [String: NSImage] = [:]

    /// `#RRGGBB[AA]`
    static func color(_ hex: String) -> NSColor? {
        let h = hex.dropFirst()
        guard hex.hasPrefix("#"), h.count == 6 || h.count == 8, let v = UInt32(h, radix: 16) else { return nil }
        let rgba = h.count == 6 ? (v << 8) | 0xFF : v
        let c = { (shift: UInt32) in CGFloat((rgba >> shift) & 0xFF) / 255 }
        return NSColor(srgbRed: c(24), green: c(16), blue: c(8), alpha: c(0))
    }

    /// X 마크(네 잎). `design/icons/app-icon.swift`의 앱 아이콘과 같은 모양이다.
    private static func mark(_ size: CGFloat) -> NSImage {
        let img = NSImage(size: NSSize(width: size, height: size), flipped: false) { r in
            let m = r.insetBy(dx: size * 0.1, dy: size * 0.1)
            let gap = m.width * 0.1, h = (m.width - gap) / 2
            let path = NSBezierPath()
            for (i, j) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let b = NSRect(x: m.minX + CGFloat(i) * (h + gap), y: m.minY + CGFloat(j) * (h + gap), width: h, height: h)
                let (rising, falling) = i == j ? (h * 0.12, h * 0.5) : (h * 0.5, h * 0.12)
                let bl = NSPoint(x: b.minX, y: b.minY), br = NSPoint(x: b.maxX, y: b.minY)
                let tr = NSPoint(x: b.maxX, y: b.maxY), tl = NSPoint(x: b.minX, y: b.maxY)
                path.move(to: NSPoint(x: b.midX, y: b.minY))
                path.appendArc(from: br, to: tr, radius: falling)
                path.appendArc(from: tr, to: tl, radius: rising)
                path.appendArc(from: tl, to: bl, radius: falling)
                path.appendArc(from: bl, to: br, radius: rising)
                path.close()
            }
            NSColor.black.setFill()
            path.fill()
            return true
        }
        img.isTemplate = true
        return img
    }

    static func image(_ name: String, size: CGFloat = 16) -> NSImage? {
        if name == "icon.x" { return mark(size) }
        if name.hasPrefix("color:") {
            guard let color = color(String(name.dropFirst("color:".count))) else { return nil }
            return NSImage(size: NSSize(width: size, height: size), flipped: false) { r in
                let path = NSBezierPath(roundedRect: r.insetBy(dx: 1, dy: 1), xRadius: Tokens.radiusSmall, yRadius: Tokens.radiusSmall)
                color.setFill()
                path.fill()
                NSColor.separatorColor.setStroke()
                path.stroke()
                return true
            }
        }
        if name.hasPrefix("app:") || name.hasPrefix("file:") {
            let key = "\(name)@\(size)"
            if let c = cache[key] { return c }
            let path = String(name.drop(while: { $0 != ":" }).dropFirst())
            let img = NSWorkspace.shared.icon(forFile: path)
            img.size = NSSize(width: size, height: size)
            if cache.count > 500 { cache.removeAll() }
            cache[key] = img
            return img
        }
        var symbol = map[name]
        if symbol == nil {
            // 접두어 단위로 가장 가까운 것
            var parts = name.split(separator: ".").map(String.init)
            while symbol == nil && parts.count > 1 {
                parts.removeLast()
                symbol = map[parts.joined(separator: ".")]
            }
        }
        let cfg = NSImage.SymbolConfiguration(pointSize: size * 0.8, weight: .regular)
        return NSImage(systemSymbolName: symbol ?? "circle", accessibilityDescription: nil)?.withSymbolConfiguration(cfg)
    }
}
