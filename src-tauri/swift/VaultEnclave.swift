//  Secure Enclave bridge for the GitPulse secrets vault.
//
//  The vault key is sealed to a P-256 key that lives in the Secure Enclave and
//  is created with `[.privateKeyUsage, .userPresence]`: the hardware will not
//  run a key agreement with it until the person passes Touch ID or the device
//  password. Four C entry points:
//
//    gitpulse_vault_enclave_available  does this Mac have a Secure Enclave
//    gitpulse_vault_enclave_create     a new enclave key; no prompt
//    gitpulse_vault_enclave_seal       software ephemeral agreement with an
//                                      enclave public key; no prompt
//    gitpulse_vault_enclave_open       reload the key from its blob and run the
//                                      agreement; THIS is what draws the prompt
//
//  Apple's documentation (the pages for `LAContext.localizedReason`,
//  `LAContext.invalidate()`, `SecureEnclave.P256.KeyAgreement.PrivateKey
//  .init(dataRepresentation:authenticationContext:)` and
//  `SecAccessControlCreateFlags.userPresence` read 2026-11-16):
//  `init(dataRepresentation:authenticationContext:)` reloads a key from its
//  blob with an `LAContext`; `.userPresence` is "either biometry or passcode"
//  (biometry need not be enrolled); `localizedReason` is the explanation shown
//  in the dialog and must not contain the app name, which the dialog shows
//  elsewhere; `invalidate()` stops pending policy evaluations, which then fail
//  with the app-cancel error. The pages do not say that a pending Secure Enclave
//  key operation is cancelled by `invalidate()` or that `localizedReason` is
//  the text of that operation's dialog: those two are inferred, not verified.
//  Probed on this host without a prompt (interactionNotAllowed): a gated key's
//  agreement throws LAError.notInteractive, a damaged blob throws a
//  CryptoTokenKit error at load or at agreement, and an ungated control key's
//  agreement equals the software side's byte for byte.
//
//  The entry points are synchronous because the Rust callers are. The prompt
//  runs on a GCD worker and the caller waits on a semaphore with a deadline; at
//  the deadline the context is invalidated, which cancels the prompt. The
//  worker writes only into a heap box it owns; the caller copies out of the box
//  after a successful wait, so a late worker can never write into memory the
//  caller has already released. No Swift concurrency is used, so nothing here
//  pulls the back-deployment concurrency shims into the process.
//
//  Every output is a caller-provided buffer with an explicit capacity; a buffer
//  that is too small or missing is a failure, never a partial write.
//
//  Result codes (the Rust side matches them by number):
//    0  ok
//    1  declined: cancelled, authentication failed, or the deadline passed
//    2  unavailable: no Secure Enclave, or no device password is set
//    3  key invalid: the blob cannot be used on this Mac (another Mac, a reset
//       enclave, damage)
//    4  failure: anything else; the message carries the error domain and code
//       and never a key, a blob or a path

import CryptoKit
import CryptoTokenKit
import Foundation
import LocalAuthentication
import Security

private let codeOK: Int32 = 0
private let codeDeclined: Int32 = 1
private let codeUnavailable: Int32 = 2
private let codeKeyInvalid: Int32 = 3
private let codeFailure: Int32 = 4

private let publicLength = 65
private let secretLength = 32

/// The first LocalAuthentication error in `error` or its underlying errors
/// (a cancelled prompt may arrive wrapped in a lower-level error, and must not
/// be mistaken for a bad key).
private func localAuthenticationError(_ error: Error) -> NSError? {
  var current: NSError? = error as NSError
  var depth = 0
  while let ns = current, depth < 8 {
    if ns.domain == LAError.errorDomain { return ns }
    current = ns.userInfo[NSUnderlyingErrorKey] as? NSError
    depth += 1
  }
  return nil
}

/// The one place that decides what an error means. Domain and code, never the
/// text: a CryptoTokenKit message can carry a key id.
private func classify(_ error: Error) -> Int32 {
  if let la = localAuthenticationError(error) {
    // A device with no password cannot evaluate the policy at all; every other
    // LocalAuthentication answer is the person (or the system) saying no.
    return la.code == LAError.Code.passcodeNotSet.rawValue ? codeUnavailable : codeDeclined
  }
  let ns = error as NSError
  if ns.domain == TKError.errorDomain {
    switch ns.code {
    case TKError.Code.corruptedData.rawValue, TKError.Code.objectNotFound.rawValue:
      return codeKeyInvalid
    case TKError.Code.canceledByUser.rawValue, TKError.Code.authenticationFailed.rawValue:
      return codeDeclined
    default:
      return codeFailure
    }
  }
  return codeFailure
}

private func describe(_ error: Error) -> String {
  let ns = error as NSError
  return "\(ns.domain) \(ns.code)"
}

private func writeMessage(_ text: String, _ out: UnsafeMutablePointer<UInt8>?, _ cap: Int32) {
  guard let out, cap > 0 else { return }
  let bytes = Array(text.utf8.prefix(Int(cap) - 1))
  for (index, byte) in bytes.enumerated() { out[index] = byte }
  out[bytes.count] = 0
}

private func wipe(_ bytes: inout [UInt8]) {
  bytes.withUnsafeMutableBytes { raw in
    if let base = raw.baseAddress { _ = memset_s(base, raw.count, 0, raw.count) }
  }
}

private func fail(
  _ code: Int32, _ text: String, _ msg: UnsafeMutablePointer<UInt8>?, _ msgCap: Int32
) -> Int32 {
  writeMessage(text, msg, msgCap)
  return code
}

/// Whether this Mac can ask the person at all: it has a Secure Enclave and a
/// device password (the policy `.deviceOwnerAuthentication`, which `.userPresence`
/// falls back to, cannot be evaluated without one). No prompt.
private func canAsk() -> Bool {
  guard SecureEnclave.isAvailable else { return false }
  var probe: NSError?
  return LAContext().canEvaluatePolicy(.deviceOwnerAuthentication, error: &probe)
}

@_cdecl("gitpulse_vault_enclave_available")
public func gitpulseVaultEnclaveAvailable() -> Int32 {
  return canAsk() ? 1 : 0
}

@_cdecl("gitpulse_vault_enclave_create")
public func gitpulseVaultEnclaveCreate(
  _ blobOut: UnsafeMutablePointer<UInt8>?, _ blobCap: Int32,
  _ blobLen: UnsafeMutablePointer<Int32>?,
  _ publicOut: UnsafeMutablePointer<UInt8>?, _ publicCap: Int32,
  _ msg: UnsafeMutablePointer<UInt8>?, _ msgCap: Int32
) -> Int32 {
  guard let blobOut, let blobLen, let publicOut, Int(publicCap) >= publicLength, blobCap > 0 else {
    return fail(codeFailure, "bad buffers", msg, msgCap)
  }
  guard canAsk() else {
    return fail(codeUnavailable, "no Secure Enclave or no device password", msg, msgCap)
  }
  var cfError: Unmanaged<CFError>?
  guard
    let access = SecAccessControlCreateWithFlags(
      nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly, [.privateKeyUsage, .userPresence],
      &cfError)
  else {
    let text = cfError.map { describe($0.takeRetainedValue() as Error) } ?? "access control"
    return fail(codeFailure, text, msg, msgCap)
  }
  do {
    let key = try SecureEnclave.P256.KeyAgreement.PrivateKey(accessControl: access)
    let blob = key.dataRepresentation
    let pub = key.publicKey.x963Representation
    guard blob.count <= Int(blobCap), pub.count == publicLength else {
      return fail(codeFailure, "unexpected key size", msg, msgCap)
    }
    blob.copyBytes(to: blobOut, count: blob.count)
    pub.copyBytes(to: publicOut, count: pub.count)
    blobLen.pointee = Int32(blob.count)
    return codeOK
  } catch {
    let code = classify(error)
    // Nothing exists yet, so "the blob is unusable" cannot be the answer here.
    return fail(code == codeKeyInvalid ? codeFailure : code, describe(error), msg, msgCap)
  }
}

@_cdecl("gitpulse_vault_enclave_seal")
public func gitpulseVaultEnclaveSeal(
  _ publicIn: UnsafePointer<UInt8>?, _ publicLen: Int32,
  _ ephemeralOut: UnsafeMutablePointer<UInt8>?, _ ephemeralCap: Int32,
  _ sharedOut: UnsafeMutablePointer<UInt8>?, _ sharedCap: Int32,
  _ msg: UnsafeMutablePointer<UInt8>?, _ msgCap: Int32
) -> Int32 {
  guard let publicIn, Int(publicLen) == publicLength, let ephemeralOut,
    Int(ephemeralCap) >= publicLength, let sharedOut, Int(sharedCap) >= secretLength
  else {
    return fail(codeFailure, "bad buffers", msg, msgCap)
  }
  guard SecureEnclave.isAvailable else {
    return fail(codeUnavailable, "no Secure Enclave", msg, msgCap)
  }
  do {
    let peer = try P256.KeyAgreement.PublicKey(
      x963Representation: Data(UnsafeBufferPointer(start: publicIn, count: publicLength)))
    let ephemeral = P256.KeyAgreement.PrivateKey()
    let shared = try ephemeral.sharedSecretFromKeyAgreement(with: peer)
    var secret = shared.withUnsafeBytes { Array($0) }
    defer { wipe(&secret) }
    let pub = ephemeral.publicKey.x963Representation
    guard secret.count == secretLength, pub.count == publicLength else {
      return fail(codeFailure, "unexpected key size", msg, msgCap)
    }
    pub.copyBytes(to: ephemeralOut, count: pub.count)
    for (index, byte) in secret.enumerated() { sharedOut[index] = byte }
    return codeOK
  } catch {
    return fail(codeFailure, describe(error), msg, msgCap)
  }
}

/// What the worker hands back. The lock makes the handoff legal; `abandoned`
/// means the caller already answered `declined` and the secret must not be kept.
private final class OpenBox: @unchecked Sendable {
  private let lock = NSLock()
  private var finished = false
  private var abandoned = false
  private var code: Int32 = codeDeclined
  private var secret: [UInt8] = []
  private var message = ""

  func finish(code: Int32, secret: [UInt8], message: String) {
    var secret = secret
    lock.lock()
    defer { lock.unlock() }
    if abandoned {
      wipe(&secret)
      return
    }
    self.code = code
    self.secret = secret
    self.message = message
    finished = true
  }

  /// Marks the call abandoned unless the worker already finished. Returns
  /// whether it finished (so the caller should use the answer after all).
  func abandonUnlessFinished() -> Bool {
    lock.lock()
    defer { lock.unlock() }
    if !finished { abandoned = true }
    return finished
  }

  /// Takes the answer out, leaving nothing behind.
  func take() -> (Int32, [UInt8], String) {
    lock.lock()
    defer { lock.unlock() }
    let answer = (code, secret, message)
    wipe(&secret)
    secret = []
    return answer
  }
}

@_cdecl("gitpulse_vault_enclave_open")
public func gitpulseVaultEnclaveOpen(
  _ blobIn: UnsafePointer<UInt8>?, _ blobLen: Int32,
  _ ephemeralIn: UnsafePointer<UInt8>?, _ ephemeralLen: Int32,
  _ reason: UnsafePointer<CChar>?, _ timeoutMs: Int32,
  _ sharedOut: UnsafeMutablePointer<UInt8>?, _ sharedCap: Int32,
  _ msg: UnsafeMutablePointer<UInt8>?, _ msgCap: Int32
) -> Int32 {
  guard let blobIn, blobLen > 0, let ephemeralIn, Int(ephemeralLen) == publicLength,
    let reason, let sharedOut, Int(sharedCap) >= secretLength
  else {
    return fail(codeFailure, "bad buffers", msg, msgCap)
  }
  guard canAsk() else {
    return fail(codeUnavailable, "no Secure Enclave or no device password", msg, msgCap)
  }
  // Everything the worker needs is copied out of the caller's memory first.
  let blob = Data(UnsafeBufferPointer(start: blobIn, count: Int(blobLen)))
  let ephemeral = Data(UnsafeBufferPointer(start: ephemeralIn, count: publicLength))
  let context = LAContext()
  context.localizedReason = String(cString: reason)
  defer { context.invalidate() }
  let box = OpenBox()
  let done = DispatchSemaphore(value: 0)
  DispatchQueue.global(qos: .userInitiated).async {
    var code = codeFailure
    var secret: [UInt8] = []
    var message = ""
    do {
      let peer = try P256.KeyAgreement.PublicKey(x963Representation: ephemeral)
      let key = try SecureEnclave.P256.KeyAgreement.PrivateKey(
        dataRepresentation: blob, authenticationContext: context)
      // This is the call the access control gates: the prompt is drawn here.
      let shared = try key.sharedSecretFromKeyAgreement(with: peer)
      secret = shared.withUnsafeBytes { Array($0) }
      code = secret.count == secretLength ? codeOK : codeFailure
      if code != codeOK { message = "unexpected key size" }
    } catch {
      code = classify(error)
      message = describe(error)
    }
    box.finish(code: code, secret: secret, message: message)
    wipe(&secret)
    done.signal()
  }
  let deadline = DispatchTime.now() + .milliseconds(Int(max(1_000, timeoutMs)))
  if done.wait(timeout: deadline) == .timedOut {
    if !box.abandonUnlessFinished() {
      return codeDeclined
    }
  }
  var (code, secret, message) = box.take()
  defer { wipe(&secret) }
  if code == codeOK {
    guard secret.count == secretLength else {
      return fail(codeFailure, "unexpected key size", msg, msgCap)
    }
    for (index, byte) in secret.enumerated() { sharedOut[index] = byte }
    return codeOK
  }
  return fail(code, message, msg, msgCap)
}
