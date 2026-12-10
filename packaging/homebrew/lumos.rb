class Lumos < Formula
  desc "Native Bash 5+ line-editor plugin with ghost autosuggestions, syntax highlighting, and inline fuzzy pickers"
  homepage "https://github.com/christian-deleon/lumos"
  version "0.5.0"
  license "MIT"

  head "https://github.com/christian-deleon/lumos.git", branch: "main"

  on_macos do
    on_arm do
      url "https://github.com/christian-deleon/lumos/releases/download/v#{version}/lumos-#{version}-darwin_aarch64.tar.gz"
      sha256 "4491be41286bebd9e5db9fca7b14f5514409ce636b276fd291b954d4c5dfc3db"
    end
    on_intel do
      url "https://github.com/christian-deleon/lumos/releases/download/v#{version}/lumos-#{version}-darwin_x86_64.tar.gz"
      sha256 "b465a1e1cdc01a247cb58f943d218790a6a93a39affb0a379d3da01ba3ed237a"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/christian-deleon/lumos/releases/download/v#{version}/lumos-#{version}-linux_aarch64.tar.gz"
      sha256 "205b07249f793dd1002021627df9791a8729e2135223040f5ac9d11a85bb925a"
    end
    on_intel do
      url "https://github.com/christian-deleon/lumos/releases/download/v#{version}/lumos-#{version}-linux_x86_64.tar.gz"
      sha256 "bd6d74525a45ea6baddb1f5ea0d6021706c358eb3d34e3a14b5ef5f682b7b1dc"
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
