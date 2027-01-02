cask "waylode" do
  # Both values are set by scripts/homebrew-cask.mjs when a release is published.
  # Until then the digest is that of an empty file, which no download can match.
  version "0.0.0"
  sha256 "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"

  url "https://github.com/bharathvbcr/WayLode/releases/download/v#{version}/Waylode_#{version}_aarch64.dmg"
  name "Waylode"
  desc "Local-first command centre for agentic coding, worktrees, and native Git"
  homepage "https://waylode.vbcr.dev/"

  livecheck do
    url :url
    regex(/^v(\d+(?:\.\d+)+(?:-beta\.\d+)?)$/i)
    strategy :github_releases do |json, regex|
      json.filter_map do |release|
        next if release["draft"]

        release["tag_name"]&.[](regex, 1)
      end
    end
  end

  depends_on arch: :arm64
  depends_on macos: :sonoma

  app "Waylode.app"
  binary "#{appdir}/Waylode.app/Contents/MacOS/waylode-hook"
  binary "#{appdir}/Waylode.app/Contents/MacOS/waylode-mcp"
  binary "#{appdir}/Waylode.app/Contents/MacOS/waylode-ptyd"

  # Not under `uninstall`, which an upgrade runs too: it would turn these agents off.
  zap launchctl: [
        "dev.vbcr.waylode.awake",
        "dev.vbcr.waylode.hygiene",
        "Waylode",
      ],
      trash:     [
        "~/.config/waylode",
        "~/Library/Application Support/dev.vbcr.waylode",
        "~/Library/Application Support/Waylode",
        "~/Library/Caches/dev.vbcr.waylode",
        "~/Library/LaunchAgents/dev.vbcr.waylode.awake.plist",
        "~/Library/LaunchAgents/dev.vbcr.waylode.hygiene.plist",
        "~/Library/LaunchAgents/Waylode.plist",
        "~/Library/Preferences/dev.vbcr.waylode.plist",
        "~/Library/Saved Application State/dev.vbcr.waylode.savedState",
      ]

  caveats <<~EOS
    Waylode is licensed under MIT OR Apache-2.0. The license texts (LICENSE-MIT
    and LICENSE-APACHE) are at https://github.com/bharathvbcr/WayLode.
  EOS
end
