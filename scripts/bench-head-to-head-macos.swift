// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/*
 * Native macOS GPU capture and CGEvent scroll wheel helper for
 * `scripts/bench-head-to-head.mjs`.
 *
 * Subcommands:
 *   probe
 *     Checks Screen Recording and Accessibility permissions and prints JSON
 *     host display/GPU metadata:
 *       {"ok":true,"screenRecording":true,"accessibility":true,"displayRefreshHz":120,"gpu":"Apple M3 Max"}
 *
 *   capture <pid> <fbPath> <width> <height> [fps]
 *     Watches for the largest on-screen window owned by <pid> (or any
 *     descendant process) and streams BGRA frames into <fbPath> via
 *     ScreenCaptureKit (with a CoreGraphics CGWindowListCreateImage fallback).
 *     The framebuffer file uses a 16-byte little-endian header:
 *       bytes  0..3:  "H2HM" magic (0x4d483248)
 *       bytes  4..7:  width  (uint32)
 *       bytes  8..11: height (uint32)
 *       bytes 12..15: seq    (uint32; 0 until first window frame arrives)
 *       bytes 16..:   width * height * 4 bytes of 32-bit BGRA pixels (1x points)
 *
 *   scroll <pid> <x> <y> <rateHz> <durationMs> [deltaPx]
 *     Sends continuous CGEvent scroll wheel events at <rateHz> (supports >60 Hz,
 *     e.g. 120 or 240 Hz without xdotool's 16 ms ceiling) directly to the app's
 *     window using mach_absolute_time() pacing.
 */

import AppKit
import CoreGraphics
import CoreMedia
import Darwin
import Foundation
import Metal
import ScreenCaptureKit

private let fbMagic: UInt32 = 0x4D48_3248 // "H2HM" little-endian
private let headerBytes = 16

private func fail(_ message: String) -> Never {
  FileHandle.standardError.write(Data((message + "\n").utf8))
  exit(2)
}

private let machSecondsPerTick: Double = {
  var info = mach_timebase_info()
  mach_timebase_info(&info)
  return Double(info.numer) / Double(info.denom) / 1e9
}()

private func machNowSeconds() -> Double {
  Double(mach_absolute_time()) * machSecondsPerTick
}

private func jsonEscape(_ text: String) -> String {
  var out = ""
  for ch in text {
    switch ch {
    case "\\": out += "\\\\"
    case "\"": out += "\\\""
    case "\n": out += "\\n"
    case "\r": out += "\\r"
    case "\t": out += "\\t"
    default: out.append(ch)
    }
  }
  return out
}

/** Collects `rootPid` and all descendant PIDs via `ps -A -o pid=,ppid=`. */
private func descendantPids(of rootPid: pid_t) -> Set<pid_t> {
  let proc = Process()
  proc.executableURL = URL(fileURLWithPath: "/bin/ps")
  proc.arguments = ["-A", "-o", "pid=,ppid="]
  let pipe = Pipe()
  proc.standardOutput = pipe
  proc.standardError = FileHandle.nullDevice
  do {
    try proc.run()
    proc.waitUntilExit()
  } catch {
    return [rootPid]
  }
  let data = pipe.fileHandleForReading.readDataToEndOfFile()
  guard let text = String(data: data, encoding: .utf8) else { return [rootPid] }
  var children: [pid_t: [pid_t]] = [:]
  for line in text.split(separator: "\n") {
    let parts = line.split(whereSeparator: { $0.isWhitespace })
    if parts.count >= 2, let pid = pid_t(parts[0]), let ppid = pid_t(parts[1]) {
      children[ppid, default: []].append(pid)
    }
  }
  var seen: Set<pid_t> = [rootPid]
  var stack: [pid_t] = [rootPid]
  while let current = stack.popLast() {
    for child in children[current] ?? [] where !seen.contains(child) {
      seen.insert(child)
      stack.append(child)
    }
  }
  return seen
}

/** Writes the 16-byte header + BGRA payload to `fd` using `pwrite`. */
private func writeAll(fd: Int32, pointer: UnsafeRawPointer, count: Int, offset: off_t) {
  var written = 0
  while written < count {
    let n = pwrite(fd, pointer.advanced(by: written), count - written, offset + off_t(written))
    if n <= 0 { break }
    written += n
  }
}

private func writeHeader(fd: Int32, width: UInt32, height: UInt32, seq: UInt32) {
  var header: [UInt32] = [fbMagic.littleEndian, width.littleEndian, height.littleEndian, seq.littleEndian]
  header.withUnsafeBytes { raw in
    if let base = raw.baseAddress {
      writeAll(fd: fd, pointer: base, count: headerBytes, offset: 0)
    }
  }
}

private final class FrameWriter: NSObject, SCStreamOutput, @unchecked Sendable {
  private let fd: Int32
  private let canvasWidth: Int
  private let canvasHeight: Int
  private let lock = NSLock()
  private var canvas: [UInt8]
  private var seq: UInt32 = 0

  init(fd: Int32, width: Int, height: Int) {
    self.fd = fd
    self.canvasWidth = width
    self.canvasHeight = height
    self.canvas = [UInt8](repeating: 0, count: width * height * 4)
  }

  func publish(bgraBase: UnsafePointer<UInt8>, srcWidth: Int, srcHeight: Int, srcStride: Int) {
    lock.lock()
    defer { lock.unlock() }
    let copyW = min(srcWidth, canvasWidth)
    let copyH = min(srcHeight, canvasHeight)
    let dstStride = canvasWidth * 4
    let rowBytes = copyW * 4
    canvas.withUnsafeMutableBytes { raw in
      guard let dstBase = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }
      memset(dstBase, 0, canvasWidth * canvasHeight * 4)
      for y in 0..<copyH {
        memcpy(dstBase + y * dstStride, bgraBase + y * srcStride, rowBytes)
      }
      writeAll(fd: fd, pointer: dstBase, count: canvasWidth * canvasHeight * 4, offset: off_t(headerBytes))
    }
    seq &+= 1
    if seq == 0 { seq = 1 }
    writeHeader(fd: fd, width: UInt32(canvasWidth), height: UInt32(canvasHeight), seq: seq)
  }

  func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
    guard type == .screen,
      let image = sample.imageBuffer,
      let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
      let info = attachments.first,
      let status = info[.status] as? Int,
      status == SCFrameStatus.complete.rawValue
    else { return }

    CVPixelBufferLockBaseAddress(image, .readOnly)
    defer { CVPixelBufferUnlockBaseAddress(image, .readOnly) }
    guard let base = CVPixelBufferGetBaseAddress(image)?.assumingMemoryBound(to: UInt8.self) else { return }
    publish(
      bgraBase: base,
      srcWidth: CVPixelBufferGetWidth(image),
      srcHeight: CVPixelBufferGetHeight(image),
      srcStride: CVPixelBufferGetBytesPerRow(image)
    )
  }
}

private func runProbe() {
  _ = NSApplication.shared
  let screenRecording = CGPreflightScreenCaptureAccess()
  let accessibility = CGPreflightPostEventAccess()
  let refreshHz = NSScreen.main?.maximumFramesPerSecond ?? NSScreen.screens.first?.maximumFramesPerSecond ?? 60
  let gpu = MTLCreateSystemDefaultDevice()?.name ?? "Unknown macOS GPU"
  let ok = screenRecording && accessibility
  print("{\"ok\":\(ok),\"screenRecording\":\(screenRecording),\"accessibility\":\(accessibility),\"displayRefreshHz\":\(refreshHz),\"gpu\":\"\(jsonEscape(gpu))\"}")
  exit(0)
}

private func findWindowCG(pids: Set<pid_t>) -> (windowID: CGWindowID, ownerPid: pid_t, bounds: CGRect)? {
  guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] else {
    return nil
  }
  var best: (windowID: CGWindowID, ownerPid: pid_t, bounds: CGRect, area: CGFloat)?
  for item in list {
    guard let owner = item[kCGWindowOwnerPID as String] as? Int32,
      pids.contains(owner),
      let layer = item[kCGWindowLayer as String] as? Int,
      layer == 0,
      let wid = item[kCGWindowNumber as String] as? UInt32,
      let boundsDict = item[kCGWindowBounds as String] as? NSDictionary,
      let bounds = CGRect(dictionaryRepresentation: boundsDict),
      bounds.width >= 200,
      bounds.height >= 150
    else { continue }
    let area = bounds.width * bounds.height
    if best == nil || area > best!.area {
      best = (wid, owner, bounds, area)
    }
  }
  return best.map { ($0.windowID, $0.ownerPid, $0.bounds) }
}

private func captureCGFallback(writer: FrameWriter, windowID: CGWindowID, fps: Double) async {
  let intervalNs = UInt64(max(1.0, 1_000_000_000.0 / fps))
  let colorSpace = CGColorSpaceCreateDeviceRGB()
  let bitmapInfo = CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue
  while !Task.isCancelled {
    if let cgImage = CGWindowListCreateImage(.null, .optionIncludingWindow, windowID, [.boundsIgnoreFraming, .nominalResolution]) {
      let w = cgImage.width
      let h = cgImage.height
      let stride = w * 4
      var buffer = [UInt8](repeating: 0, count: stride * h)
      let drew = buffer.withUnsafeMutableBytes { raw -> Bool in
        guard let ctx = CGContext(
          data: raw.baseAddress,
          width: w,
          height: h,
          bitsPerComponent: 8,
          bytesPerRow: stride,
          space: colorSpace,
          bitmapInfo: bitmapInfo
        ) else { return false }
        ctx.draw(cgImage, in: CGRect(x: 0, y: 0, width: w, height: h))
        return true
      }
      if drew {
        buffer.withUnsafeBytes { raw in
          if let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) {
            writer.publish(bgraBase: base, srcWidth: w, srcHeight: h, srcStride: stride)
          }
        }
      }
    }
    try? await Task.sleep(nanoseconds: intervalNs)
  }
}

private func runCapture(args: [String]) async {
  guard args.count >= 4,
    let rootPid = pid_t(args[0]),
    let width = Int(args[2]), width > 0,
    let height = Int(args[3]), height > 0
  else {
    fail("usage: capture <pid> <fbPath> <width> <height> [fps]")
  }
  let fbPath = args[1]
  let fps = args.count >= 5 ? (Double(args[4]) ?? 240.0) : 240.0
  _ = NSApplication.shared

  let fd = open(fbPath, O_RDWR | O_CREAT | O_TRUNC, 0o600)
  guard fd >= 0 else { fail("failed to open framebuffer file: \(fbPath)") }
  let totalSize = off_t(headerBytes + width * height * 4)
  guard ftruncate(fd, totalSize) == 0 else { fail("failed to size framebuffer file: \(fbPath)") }
  writeHeader(fd: fd, width: UInt32(width), height: UInt32(height), seq: 0)

  let writer = FrameWriter(fd: fd, width: width, height: height)

  // Wait until the app opens a visible window on screen.
  var targetWindow: SCWindow?
  while targetWindow == nil {
    let pids = descendantPids(of: rootPid)
    if let content = try? await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true) {
      targetWindow = content.windows
        .filter { window in
          guard let owner = window.owningApplication?.processID else { return false }
          return pids.contains(owner) && window.frame.width >= 200 && window.frame.height >= 150
        }
        .max(by: { $0.frame.width * $0.frame.height < $1.frame.width * $1.frame.height })
    }
    if targetWindow == nil {
      if let cgWin = findWindowCG(pids: pids) {
        // ScreenCaptureKit may not have returned a window yet; retry briefly before falling back.
        try? await Task.sleep(nanoseconds: 20_000_000)
        if let content = try? await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true),
          let match = content.windows.first(where: { $0.windowID == cgWin.windowID })
        {
          targetWindow = match
          break
        }
        await captureCGFallback(writer: writer, windowID: cgWin.windowID, fps: fps)
        return
      }
      try? await Task.sleep(nanoseconds: 10_000_000)
    }
  }

  guard let window = targetWindow else { fail("no window found for pid \(rootPid)") }
  let filter = SCContentFilter(desktopIndependentWindow: window)
  let config = SCStreamConfiguration()
  config.width = max(1, min(Int(window.frame.width.rounded()), width))
  config.height = max(1, min(Int(window.frame.height.rounded()), height))
  config.minimumFrameInterval = CMTime(value: 1, timescale: Int32(max(1, min(240, Int(fps.rounded())))))
  config.queueDepth = 8
  config.pixelFormat = kCVPixelFormatType_32BGRA
  config.showsCursor = false

  let stream = SCStream(filter: filter, configuration: config, delegate: nil)
  do {
    try stream.addStreamOutput(writer, type: .screen, sampleHandlerQueue: DispatchQueue(label: "h2h.capture", qos: .userInteractive))
    try await withCheckedThrowingContinuation { (done: CheckedContinuation<Void, Error>) in
      stream.startCapture { error in
        if let error { done.resume(throwing: error) } else { done.resume() }
      }
    }
  } catch {
    await captureCGFallback(writer: writer, windowID: window.windowID, fps: fps)
    return
  }

  // Keep streaming until terminated by SIGTERM/SIGINT.
  while !Task.isCancelled {
    try? await Task.sleep(nanoseconds: 500_000_000)
  }
}

private func runScroll(args: [String]) {
  guard args.count >= 5,
    let rootPid = pid_t(args[0]),
    let localX = Double(args[1]),
    let localY = Double(args[2]),
    let rateHz = Double(args[3]), rateHz > 0,
    let durationMs = Double(args[4]), durationMs > 0
  else {
    fail("usage: scroll <pid> <x> <y> <rateHz> <durationMs> [deltaPx]")
  }
  let deltaPx = args.count >= 6 ? (Int32(args[5]) ?? -24) : -24
  _ = NSApplication.shared

  guard CGPreflightPostEventAccess() else {
    fail("not allowed to post CGEvent input: grant Accessibility permission in Privacy & Security")
  }

  let pids = descendantPids(of: rootPid)
  guard let target = findWindowCG(pids: pids) else {
    fail("process \(rootPid) has no visible window on screen")
  }

  typealias PlaceInWindow = @convention(c) (CGEvent, CGPoint) -> Void
  let placeInWindow: PlaceInWindow? = dlsym(dlopen(nil, RTLD_NOW), "CGEventSetWindowLocation")
    .map { unsafeBitCast($0, to: PlaceInWindow.self) }

  let clampedX = max(1, min(localX, Double(target.bounds.width) - 1))
  let clampedY = max(1, min(localY, Double(target.bounds.height) - 1))
  let screenPoint = CGPoint(x: Double(target.bounds.minX) + clampedX, y: Double(target.bounds.minY) + clampedY)
  let windowPoint = CGPoint(x: clampedX, y: clampedY)

  let source = CGEventSource(stateID: .privateState)
  let totalEvents = max(1, Int((durationMs / 1000.0) * rateHz))
  let began = machNowSeconds()
  for i in 0..<totalEvents {
    let due = began + Double(i) / rateHz
    while machNowSeconds() < due {
      usleep(200)
    }
    guard let event = CGEvent(
      scrollWheelEvent2Source: source,
      units: .pixel,
      wheelCount: 1,
      wheel1: deltaPx,
      wheel2: 0,
      wheel3: 0
    ) else { continue }
    event.location = screenPoint
    event.setIntegerValueField(.scrollWheelEventIsContinuous, value: 1)
    let phase: Int64 = i == 0 ? 1 : (i == totalEvents - 1 ? 4 : 2)
    event.setIntegerValueField(.scrollWheelEventScrollPhase, value: phase)
    // Field 51 sets the target CGWindowID so postToPid delivers to the right window without moving the cursor.
    if let windowField = CGEventField(rawValue: 51) {
      event.setIntegerValueField(windowField, value: Int64(target.windowID))
    }
    placeInWindow?(event, windowPoint)
    event.postToPid(target.ownerPid)
  }
  exit(0)
}

let rawArgs = Array(CommandLine.arguments.dropFirst())
guard let subcommand = rawArgs.first else {
  fail("usage: bench-head-to-head-macos.swift <probe|capture|scroll> ...")
}
let subArgs = Array(rawArgs.dropFirst())

switch subcommand {
case "probe":
  runProbe()
case "capture":
  await runCapture(args: subArgs)
case "scroll":
  runScroll(args: subArgs)
default:
  fail("unknown subcommand: \(subcommand)")
}
