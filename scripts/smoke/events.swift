// Synthesized mouse events + display geometry for the app smoke
// suite. All coordinates are global display points with a TOP-LEFT
// origin — the same space as AX frames and AppleScript `click at`.
//
// Modes:
//   --displays        print active display bounds, one per line: "x y w h"
//   --location        print current cursor position as "x,y"
//   --move X Y        post a mouseMoved to (X, Y)
//   --fastclick X Y   down + 60ms + up in ONE invocation — a
//                     deterministic click pair (two invocations would
//                     interleave a slow swift startup between them)
//   --rightclick X Y  right-button down + 60ms + up, same pairing
import CoreGraphics
import Foundation

func post(_ type: CGEventType, at p: CGPoint, button: CGMouseButton = .left) {
    CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: p, mouseButton: button)?
        .post(tap: .cghidEventTap)
}

func click(at p: CGPoint, pressMs usec: useconds_t = 60_000, button: CGMouseButton = .left) {
    let down: CGEventType = button == .right ? .rightMouseDown : .leftMouseDown
    let up: CGEventType = button == .right ? .rightMouseUp : .leftMouseUp
    post(down, at: p, button: button)
    usleep(usec)
    post(up, at: p, button: button)
}

func usage() -> Never {
    FileHandle.standardError.write(
        Data("usage: events.swift --displays | --location | --move X Y | --fastclick X Y | --rightclick X Y\n".utf8))
    exit(64)
}

let args = Array(CommandLine.arguments.dropFirst())
guard !args.isEmpty else { usage() }

switch args[0] {
case "--displays":
    var ids = [CGDirectDisplayID](repeating: 0, count: 16)
    var n: UInt32 = 0
    CGGetActiveDisplayList(16, &ids, &n)
    for id in ids.prefix(Int(n)) {
        let b = CGDisplayBounds(id)
        print("\(Int(b.minX)) \(Int(b.minY)) \(Int(b.width)) \(Int(b.height))")
    }
case "--location":
    if let loc = CGEvent(source: nil)?.location {
        print("\(Int(loc.x)),\(Int(loc.y))")
    }
case "--move", "--fastclick", "--rightclick":
    guard args.count >= 3, let x = Double(args[1]), let y = Double(args[2]) else { usage() }
    let p = CGPoint(x: x, y: y)
    post(.mouseMoved, at: p)
    if args[0] == "--fastclick" {
        click(at: p)
    } else if args[0] == "--rightclick" {
        click(at: p, button: .right)
    }
default:
    usage()
}
