// Key presses posted to one process, as the window server delivers them to
// its key window, without the user's keyboard or the front app.
//
//   postkeys PID TEXT...    each argument is typed: lowercase letters, digits
//                           and spaces; "key:return", "key:escape",
//                           "key:up", "key:down" and "key:delete" press that
//                           key instead
import CoreGraphics
import Foundation

let codes: [Character: CGKeyCode] = [
  "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9,
  "b": 11, "q": 12, "w": 13, "e": 14, "r": 15, "y": 16, "t": 17, "1": 18, "2": 19,
  "3": 20, "4": 21, "6": 22, "5": 23, "9": 25, "7": 26, "8": 28, "0": 29, "o": 31,
  "u": 32, "i": 34, "p": 35, "l": 37, "j": 38, "k": 40, "n": 45, "m": 46, " ": 49,
]
let named: [String: CGKeyCode] = [
  "return": 36, "escape": 53, "up": 126, "down": 125, "delete": 51,
]

let args = CommandLine.arguments
guard args.count >= 3, let pid = pid_t(args[1]) else {
  FileHandle.standardError.write("usage: postkeys PID TEXT...\n".data(using: .utf8)!)
  exit(2)
}
let source = CGEventSource(stateID: .privateState)

func press(_ code: CGKeyCode, _ text: String?) {
  for down in [true, false] {
    guard let event = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: down) else {
      continue
    }
    if let text {
      let units = Array(text.utf16)
      event.keyboardSetUnicodeString(stringLength: units.count, unicodeString: units)
    }
    event.postToPid(pid)
    usleep(15_000)
  }
  usleep(25_000)
}

for arg in args.dropFirst(2) {
  if arg.hasPrefix("key:") {
    guard let code = named[String(arg.dropFirst(4))] else {
      FileHandle.standardError.write("no key \(arg)\n".data(using: .utf8)!)
      exit(2)
    }
    press(code, nil)
    continue
  }
  for c in arg {
    guard let code = codes[c] else {
      FileHandle.standardError.write("can't type \(c)\n".data(using: .utf8)!)
      exit(2)
    }
    press(code, String(c))
  }
}
