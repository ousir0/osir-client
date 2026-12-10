import AppKit
import ApplicationServices
import Foundation

func fail(_ message: String) -> Never {
    fputs(message + "\n", stderr)
    exit(1)
}

let args = CommandLine.arguments
guard args.count == 5, let pid = Int32(args[1]), pid > 0 else { fail("Invalid updater test target") }
let appURL = URL(fileURLWithPath: args[2]).resolvingSymlinksInPath().standardizedFileURL
let labels: [String] = args[3] == "schema31"
    ? ["升级应用", "Upgrade app"]
    : ["更新并重启", "Update and restart"]
let click = args[4] == "click"
let deadline = Date().addingTimeInterval(90)
guard AXIsProcessTrusted() else { fail("Accessibility is unavailable on this runner") }

func attribute(_ node: AXUIElement, _ key: String) -> CFTypeRef? {
    var value: CFTypeRef?
    guard AXUIElementCopyAttributeValue(node, key as CFString, &value) == .success else { return nil }
    return value
}

while Date() < deadline {
    guard let app = NSRunningApplication(processIdentifier: pid),
          app.bundleIdentifier == "com.osir.client",
          app.bundleURL?.resolvingSymlinksInPath().standardizedFileURL == appURL else {
        Thread.sleep(forTimeInterval: 0.5)
        continue
    }
    app.activate(options: [.activateAllWindows])
    var queue = [AXUIElementCreateApplication(pid)]
    var index = 0
    while index < queue.count && index < 10000 {
        let node = queue[index]
        index += 1
        let role = attribute(node, kAXRoleAttribute) as? String
        let enabled = attribute(node, kAXEnabledAttribute) as? Bool
        let names = [kAXTitleAttribute, kAXDescriptionAttribute, kAXValueAttribute]
            .compactMap { attribute(node, $0) as? String }
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
        if role == kAXButtonRole, enabled != false, let label = names.first(where: labels.contains) {
            if click && AXUIElementPerformAction(node, kAXPressAction as CFString) != .success {
                fail("Could not click the shipped updater button")
            }
            print(label)
            exit(0)
        }
        queue += attribute(node, kAXChildrenAttribute) as? [AXUIElement] ?? []
    }
    Thread.sleep(forTimeInterval: 1)
}
fail("The shipped updater did not show an enabled button")
