// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/*
 * Films a terminal window of any app while it is scrolled, and measures from the
 * pixels how far the text moved in each frame. It asks the app nothing, so a
 * native terminal and one in a webview are measured the same way.
 *
 *   swift scripts/terminal-motion-bench.swift <pid> <left,top,width,height> <rounds> [events a second] [window number] [--keys]
 *
 * The box is the part of the window to watch, in points from its top left: text
 * only, no scroll bar. Without a window number it is the largest window of that
 * process: name one when there are several, or the wrong one may be scrolled. Fill
 * the terminal with scripts/terminal-motion-text.mjs first. Needs screen recording
 * and accessibility permission. The scroll events go to that process alone and do
 * not move the pointer.
 *
 * Prints one JSON line a round: a flick up, and its mirror image down.
 *   offPt    how far the text was from where it belonged, points: the root mean
 *            square over every refresh of the display, against the events that
 *            were sent, a constant delay (`lagMs`) allowed
 *   lagMs    that delay
 *   jerk     median change of the distance moved from one refresh to the next, points
 *   fps      new pictures a second while the text moved, of `hz` possible
 *   gapMs    the longest time without a new picture inside the motion
 *   scale    points moved for each point asked
 * All but `scale` stop at the last event: how long a terminal then takes to
 * settle on a whole row is not the motion.
 *
 * With --keys it types instead: an x and then a backspace each round. Run `cat`
 * in the terminal, with the cursor hidden (a blink is a new picture too), and
 * give it the keyboard. One JSON line a key:
 *   ms       from the key event to the display of the first picture that differs
 */
import AppKit
import CoreMedia
import ScreenCaptureKit

struct Frame { let at: Double; let rows: [SIMD8<Float>] }

final class Recorder: NSObject, SCStreamOutput, @unchecked Sendable {
  private let lock = NSLock()
  private var kept: [Frame] = []
  func take() -> [Frame] { lock.lock(); defer { kept = []; lock.unlock() }; return kept }

  func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
    guard type == .screen, let image = sample.imageBuffer,
      let info = (CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]])?.first,
      let raw = info[.status] as? Int, raw == SCFrameStatus.complete.rawValue,
      let shown = info[.displayTime] as? UInt64
    else { return }
    CVPixelBufferLockBaseAddress(image, .readOnly)
    defer { CVPixelBufferUnlockBaseAddress(image, .readOnly) }
    let (width, height, stride) = (CVPixelBufferGetWidth(image), CVPixelBufferGetHeight(image), CVPixelBufferGetBytesPerRow(image))
    let base = CVPixelBufferGetBaseAddress(image)!.assumingMemoryBound(to: UInt8.self)
    var rows = [SIMD8<Float>](repeating: .zero, count: height)
    // Eight sums of brightness across each line of pixels: enough to tell any line of text from any other.
    let band = width / 8
    for y in 0..<height {
      let line = base + y * stride
      for b in 0..<8 {
        var sum = 0
        for x in Swift.stride(from: b * band, to: (b + 1) * band, by: 2) { sum += Int(line[x * 4 + 1]) }
        rows[y][b] = Float(sum) / Float(band / 2)
      }
    }
    lock.lock(); kept.append(Frame(at: seconds(shown), rows: rows)); lock.unlock()
  }
}

let ticks: Double = { var t = mach_timebase_info(); mach_timebase_info(&t); return Double(t.numer) / Double(t.denom) / 1e9 }()
func seconds(_ mach: UInt64) -> Double { Double(mach) * ticks }
func fail(_ why: String) -> Never { FileHandle.standardError.write(Data((why + "\n").utf8)); exit(2) }

/** Pixels the picture moved down between two frames, and how badly the best fit fits. */
func moved(_ a: Frame, _ b: Frame, near guess: Int) -> (px: Int, error: Float) {
  let height = a.rows.count
  func cost(_ d: Int, _ step: Int) -> Float {
    var (sum, n): (Float, Float) = (0, 0)
    for y in Swift.stride(from: max(0, d), to: min(height, height + d), by: step) {
      let gap = b.rows[y] - a.rows[y - d]
      sum += (gap * gap).sum(); n += 1
    }
    return n < Float(height) / Float(step) * 0.4 ? .infinity : sum / n
  }
  var best = (px: 0, error: cost(0, 1))
  if best.error < 0.5 { return best }
  for d in (guess - height / 2)...(guess + height / 2) where abs(d) < height * 6 / 10 {
    let c = cost(d, 3)
    if c < best.error { let full = cost(d, 1); if full < best.error { best = (d, full) } }
  }
  return best
}

func median(_ v: [Double]) -> Double { v.isEmpty ? .nan : v.sorted()[v.count / 2] }

// A command line tool has no window server connection until something asks for one.
_ = NSApplication.shared
let typing = CommandLine.arguments.contains("--keys")
let args = CommandLine.arguments.filter { $0 != "--keys" }
guard args.count >= 4, let pid = pid_t(args[1]), let rounds = Int(args[3]) else { fail("usage: <pid> <left,top,width,height> <rounds> [events a second] [window number] [--keys]") }
let box = args[2].split(separator: ",").compactMap { Double($0) }
guard box.count == 4 else { fail("the box is left,top,width,height in points") }
guard let rate = args.count > 4 ? Double(args[4]) : 120, rate > 0 else { fail("the events a second are a number above 0") }
let only = args.count > 5 ? CGWindowID(args[5]) : nil
if args.count > 5 && only == nil { fail("the window number is a whole number") }

guard CGPreflightPostEventAccess() else { fail("not allowed to send events: allow the app this runs from under Privacy & Security, Accessibility") }
let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
guard let window = content.windows.filter({ $0.owningApplication?.processID == pid && $0.frame.width > 400 && (only == nil || $0.windowID == only) }).max(by: { $0.frame.width * $0.frame.height < $1.frame.width * $1.frame.height })
else { fail("process \(pid) has no window\(only.map { " \($0)" } ?? "") on screen") }
let filter = SCContentFilter(desktopIndependentWindow: window)
let scale = Double(filter.pointPixelScale)
let config = SCStreamConfiguration()
config.sourceRect = CGRect(x: box[0], y: box[1], width: box[2], height: box[3])
(config.width, config.height) = (Int(box[2] * scale), Int(box[3] * scale))
config.minimumFrameInterval = CMTime(value: 1, timescale: 240)
config.queueDepth = 8
config.pixelFormat = kCVPixelFormatType_32BGRA
config.showsCursor = false
let recorder = Recorder()
let stream = SCStream(filter: filter, configuration: config, delegate: nil)
try stream.addStreamOutput(recorder, type: .screen, sampleHandlerQueue: DispatchQueue(label: "frames", qos: .userInteractive))
try await withCheckedThrowingContinuation { (done: CheckedContinuation<Void, Error>) in
  stream.startCapture { error in if let error { done.resume(throwing: error) } else { done.resume() } }
}
try await Task.sleep(for: .milliseconds(400))

typealias PlaceInWindow = @convention(c) (CGEvent, CGPoint) -> Void
guard let symbol = dlsym(dlopen(nil, RTLD_NOW), "CGEventSetWindowLocation") else { fail("this macOS has no CGEventSetWindowLocation") }
let placeInWindow = unsafeBitCast(symbol, to: PlaceInWindow.self)

/** One flick: speed rises and falls as a half sine over `span` seconds, `travel` points in all. */
let (span, travel) = (1.2, 1_800.0)
func flick(_ sign: Double) -> [(at: Double, place: Double)] {
  let source = CGEventSource(stateID: .privateState)
  let at = CGPoint(x: window.frame.minX + box[0] + box[2] / 2, y: window.frame.minY + box[1] + box[3] / 2)
  let count = Int(span * rate)
  var sent = 0.0
  var log: [(at: Double, place: Double)] = []
  let began = seconds(mach_absolute_time())
  for i in 0...count {
    let due = began + Double(i) / rate
    while seconds(mach_absolute_time()) < due { usleep(200) }
    let want = (travel * (1 - cos(.pi * Double(i) / Double(count))) / 2).rounded()
    let step = want - sent
    sent = want
    guard let event = CGEvent(scrollWheelEvent2Source: source, units: .pixel, wheelCount: 1, wheel1: Int32(step * sign), wheel2: 0, wheel3: 0) else { continue }
    event.location = at
    event.setIntegerValueField(.scrollWheelEventIsContinuous, value: 1)
    event.setIntegerValueField(.scrollWheelEventScrollPhase, value: i == 0 ? 1 : i == count ? 4 : 2)
    // Which window it is for: an event sent to a process is not looked up by place.
    // An event sent to a process is not looked up by place, so it says itself which
    // window it is for and where in it. Neither has a public name: field 51 is the number.
    event.setIntegerValueField(CGEventField(rawValue: 51)!, value: Int64(window.windowID))
    placeInWindow(event, CGPoint(x: at.x - window.frame.minX, y: at.y - window.frame.minY))
    event.postToPid(pid)
    log.append((seconds(mach_absolute_time()), sent * sign))
  }
  return log
}

let hz = Double(NSScreen.screens.first { screen in
  // AppKit counts up from the bottom of the first screen, the window server down from its top.
  let top = NSScreen.screens[0].frame.maxY - screen.frame.maxY
  return CGRect(x: screen.frame.minX, y: top, width: screen.frame.width, height: screen.frame.height).contains(CGPoint(x: window.frame.midX, y: window.frame.midY))
}?.maximumFramesPerSecond ?? 60)

/** The place last reached by `t`. */
func place(_ log: [(at: Double, place: Double)], at t: Double) -> Double {
  guard let next = log.firstIndex(where: { $0.at > t }) else { return log.last!.place }
  if next == 0 { return 0 }
  let (a, b) = (log[next - 1], log[next])
  return a.place + (b.place - a.place) * (t - a.at) / (b.at - a.at)
}
func tenths(_ v: Double) -> Double { (v * 10).rounded() / 10 }

/** Sends one key and says how long the picture took to change, or why that cannot be said. */
func echo(_ code: CGKeyCode, _ text: String?) async throws -> String {
  // A different moment of the display's refresh each time.
  try await Task.sleep(for: .microseconds(Int.random(in: 250_000...330_000)))
  let before = recorder.take()
  let source = CGEventSource(stateID: .privateState)
  let sent = seconds(mach_absolute_time())
  for down in [true, false] {
    guard let event = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: down) else { return "\"error\":\"no key event\"" }
    if let text { let units = Array(text.utf16); event.keyboardSetUnicodeString(stringLength: units.count, unicodeString: units) }
    event.postToPid(pid)
  }
  try await Task.sleep(for: .milliseconds(220))
  let after = recorder.take()
  guard let last = before.last ?? after.first else { return "\"error\":\"no picture\"" }
  guard let hit = after.first(where: { $0.rows != last.rows }) else { return "\"error\":\"nothing changed\"" }
  return hit.at < sent ? "\"error\":\"changed before the key\"" : "\"ms\":\(tenths((hit.at - sent) * 1000))"
}

for round in 0..<(typing ? rounds : 0) {
  print("{\"round\":\(round),\"key\":\"x\",\(try await echo(7, "x"))}")
  print("{\"round\":\(round),\"key\":\"backspace\",\(try await echo(51, nil))}")
}
for round in 0..<(typing ? 0 : rounds) {
  for sign in [1.0, -1.0] {
    _ = recorder.take()
    let asked = flick(sign)
    try await Task.sleep(for: .milliseconds(500))
    let frames = recorder.take()
    // Only new pictures count: the stream repeats frames in which nothing changed.
    var (shown, worst, guess): ([(at: Double, place: Double)], Float, Int) = ([], 0, 0)
    var total = 0.0
    for (a, b) in zip(frames, frames.dropFirst()) {
      let m = moved(a, b, near: guess)
      worst = max(worst, m.error)
      guard m.px != 0 else { continue }
      guess = m.px; total += Double(m.px) / scale
      shown.append((b.at, total))
    }
    guard shown.count > 5 else { print("{\"round\":\(round),\"sign\":\(Int(sign)),\"error\":\"nothing moved\"}"); continue }
    let ratio = total / asked.last!.place
    shown.removeAll { $0.at > asked.last!.at }
    guard shown.count > 5 else { print("{\"round\":\(round),\"sign\":\(Int(sign)),\"error\":\"nothing moved in time\"}"); continue }
    let refreshes = Array(stride(from: shown[0].at, to: shown.last!.at, by: 1 / hz))
    // What the display held at each refresh: the last picture up to then.
    var (held, k): ([Double], Int) = ([], 0)
    for t in refreshes { while k + 1 < shown.count && shown[k + 1].at <= t + 0.0005 { k += 1 }; held.append(shown[k].place) }
    var best = (off: Double.infinity, lag: 0.0)
    for lag in stride(from: 0.0, through: 0.15, by: 0.0005) {
      let sum = zip(refreshes, held).reduce(0.0) { $0 + pow($1.1 - ratio * place(asked, at: $1.0 - lag), 2) }
      let off = (sum / Double(refreshes.count)).squareRoot()
      if off < best.off { best = (off, lag) }
    }
    let steps = zip(held, held.dropFirst()).map { $1 - $0 }
    let gaps = zip(shown, shown.dropFirst()).map { $1.at - $0.at }
    let row: [(String, Double)] = [
      ("round", Double(round)), ("sign", sign), ("offPt", tenths(best.off)), ("lagMs", tenths(best.lag * 1000)),
      ("jerk", tenths(median(zip(steps, steps.dropFirst()).map { abs($1 - $0) }))), ("fps", tenths(Double(shown.count - 1) / (shown.last!.at - shown[0].at))), ("hz", hz),
      ("gapMs", tenths(gaps.max()! * 1000)), ("scale", (ratio * 1000).rounded() / 1000), ("fit", Double(worst.rounded())),
    ]
    print("{" + row.map { "\"\($0.0)\":\($0.1.formatted(.number.grouping(.never)))" }.joined(separator: ",") + "}")
  }
}
await withCheckedContinuation { done in stream.stopCapture { _ in done.resume() } }
