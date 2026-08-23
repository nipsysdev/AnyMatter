// Synthesized mouse events + display geometry for the overlay smoke
// suite (story #40). All coordinates are global display points with a
// TOP-LEFT origin — the same space as AX frames and AppleScript
// `click at`.
//
// Modes:
//   --displays        print active display bounds, one per line: "x y w h"
//   --location        print current cursor position as "x,y"
//   --move X Y        post a mouseMoved to (X, Y)
//   --down X Y        post leftMouseDown at (X, Y)
//   --up X Y          post leftMouseUp at (X, Y)
//   --fastclick X Y   down + 60ms + up in ONE invocation — the only way
//                     a release lands inside the app's 120ms hide fade
//                     (swift startup alone exceeds the fade window)
//   --dblclick X Y    two full clicks in ONE invocation (60ms press,
//                     80ms gap) — swift startup would otherwise blow
//                     the app's 400ms double-click window
import CoreGraphics
import Foundation

func post(_ type: CGEventType, at p: CGPoint) {
    CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: p, mouseButton: .left)?
        .post(tap: .cghidEventTap)
}

func click(at p: CGPoint, pressMs usec: useconds_t = 60_000) {
    post(.leftMouseDown, at: p)
    usleep(usec)
    post(.leftMouseUp, at: p)
}

func usage() -> Never {
    FileHandle.standardError.write(
        Data("usage: events.swift --displays | --location | --move X Y | --down X Y | --up X Y | --fastclick X Y | --dblclick X Y\n".utf8))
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
case "--move", "--down", "--up", "--fastclick", "--dblclick":
    guard args.count >= 3, let x = Double(args[1]), let y = Double(args[2]) else { usage() }
    let p = CGPoint(x: x, y: y)
    post(.mouseMoved, at: p)
    switch args[0] {
    case "--down":
        post(.leftMouseDown, at: p)
    case "--up":
        post(.leftMouseUp, at: p)
    case "--fastclick":
        click(at: p)
    case "--dblclick":
        click(at: p)
        usleep(80_000)
        click(at: p)
    default:
        break
    }
default:
    usage()
}
