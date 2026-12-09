class Lumos < Formula
  desc "Native Bash 5+ line-editor plugin with ghost autosuggestions, syntax highlighting, and inline fuzzy pickers"
  homepage "https://github.com/christian-deleon/lumos"
  version "0.1.0"
  license "MIT"

  head "https://github.com/christian-deleon/lumos.git", branch: "main"

  on_macos do
    on_arm do
      url "https://github.com/christian-deleon/lumos/releases/download/v#{version}/lumos-#{version}-darwin_aarch64.tar.gz"
      sha256 "b79c4f88ec1e36606ce4aa5d8271699ab4fff6af1b94ad354cf3cdf19fc44526"
    end
    on_intel do
      url "https://github.com/christian-deleon/lumos/releases/download/v#{version}/lumos-#{version}-darwin_x86_64.tar.gz"
      sha256 "902c795c302df4a91dcb192b1eb9dd8c90d837b1eceb46563cc0414519bdd598"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/christian-deleon/lumos/releases/download/v#{version}/lumos-#{version}-linux_aarch64.tar.gz"
      sha256 "9efd55489bea02ba16af2a5e48837fb8e0fc990627ae8932df757ec784c3af2d"
    end
    on_intel do
      url "https://github.com/christian-deleon/lumos/releases/download/v#{version}/lumos-#{version}-linux_x86_64.tar.gz"
      sha256 "96dc69f3027ec6e487f938385cfc5e5aa705951b1fba60d43e9d39c0fa6cf804"
    end
  end

  depends_on "bash"
  depends_on "rust" => :build if build.head?

  def install
    if build.head?
      system "cargo", "build", "--release", "--locked"
      so = OS.mac? ? "target/release/liblumos.dylib" : "target/release/liblumos.so"
      (lib/"lumos").install so => "lumos.so"
      (share/"lumos").install "share/lumos.bash"
    else
      (lib/"lumos").install "lumos.so"
      (share/"lumos").install "lumos.bash"
    end
  end

  def caveats
    <<~EOS
      Add this line to the end of your ~/.bashrc:
        [[ -f "#{HOMEBREW_PREFIX}/share/lumos/lumos.bash" ]] && source "#{HOMEBREW_PREFIX}/share/lumos/lumos.bash"

      On macOS, make sure you are running Homebrew's Bash 5+ (#{HOMEBREW_PREFIX}/bin/bash),
      not Apple's bundled Bash 3.2 (/bin/bash).
    EOS
  end

  test do
    assert_predicate lib/"lumos/lumos.so", :exist?
    assert_predicate share/"lumos/lumos.bash", :exist?
  end
end
