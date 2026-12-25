// Prints "<window id> <width>x<height>" for each on-screen window of a process.
// Usage: swift window-id.swift <pid>
import CoreGraphics
import Foundation

guard CommandLine.arguments.count == 2, let pid = Int(CommandLine.arguments[1]) else {
  print("usage: swift window-id.swift <pid>")
  exit(2)
}
let windows =
  CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
for window in windows
where window[kCGWindowOwnerPID as String] as? Int == pid
  && window[kCGWindowLayer as String] as? Int == 0
{
  guard let id = window[kCGWindowNumber as String] as? Int,
    let bounds = window[kCGWindowBounds as String] as? [String: Any],
    let width = bounds["Width"] as? Double, let height = bounds["Height"] as? Double
  else { continue }
  print(id, "\(Int(width))x\(Int(height))")
}
