cask "waylode" do
  version "0.2.0-beta.2"
  # Updated automatically by scripts/update-package-manifests.mjs from Waylode_<version>_SHA256SUMS.txt during release publishing.
  sha256 "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"

  url "https://github.com/bharathvbcr/GitPulse/releases/download/v#{version}/Waylode_#{version}_universal.dmg",
      verified: "github.com/bharathvbcr/GitPulse/"
  name "Waylode"
  desc "Local-first command centre for agentic coding, worktrees, and native Git"
  homepage "https://github.com/bharathvbcr/GitPulse"

  livecheck do
    url :url
    strategy :github_latest
  end

  auto_updates true
  depends_on macos: ">= :sonoma"

  app "Waylode.app"
  binary "#{appdir}/Waylode.app/Contents/MacOS/waylode-mcp"
  binary "#{appdir}/Waylode.app/Contents/MacOS/waylode-hook"
  binary "#{appdir}/Waylode.app/Contents/MacOS/waylode-ptyd"

  zap trash: [
    "~/.config/waylode",
    "~/Library/Application Support/dev.vbcr.waylode",
    "~/Library/Caches/dev.vbcr.waylode",
    "~/Library/Preferences/dev.vbcr.waylode.plist",
    "~/Library/Saved Application State/dev.vbcr.waylode.savedState",
  ]
end
