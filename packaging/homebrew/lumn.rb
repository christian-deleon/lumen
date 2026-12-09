class Lumn < Formula
  desc "Native Bash 5+ line-editor plugin with ghost autosuggestions, syntax highlighting, and inline fuzzy pickers"
  homepage "https://github.com/christian-deleon/lumn"
  version "0.1.0"
  license "MIT"

  head "https://github.com/christian-deleon/lumn.git", branch: "main"

  on_macos do
    on_arm do
      url "https://github.com/christian-deleon/lumn/releases/download/v#{version}/lumn-#{version}-darwin_aarch64.tar.gz"
      sha256 "REPLACE_WITH_DARWIN_AARCH64_SHA256"
    end
    on_intel do
      url "https://github.com/christian-deleon/lumn/releases/download/v#{version}/lumn-#{version}-darwin_x86_64.tar.gz"
      sha256 "REPLACE_WITH_DARWIN_X86_64_SHA256"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/christian-deleon/lumn/releases/download/v#{version}/lumn-#{version}-linux_aarch64.tar.gz"
      sha256 "REPLACE_WITH_LINUX_AARCH64_SHA256"
    end
    on_intel do
      url "https://github.com/christian-deleon/lumn/releases/download/v#{version}/lumn-#{version}-linux_x86_64.tar.gz"
      sha256 "REPLACE_WITH_LINUX_X86_64_SHA256"
    end
  end

  depends_on "bash"
  depends_on "rust" => :build if build.head?

  def install
    if build.head?
      system "cargo", "build", "--release", "--locked"
      so = OS.mac? ? "target/release/liblumn.dylib" : "target/release/liblumn.so"
      (lib/"lumn").install so => "lumn.so"
      (share/"lumn").install "share/lumn.bash"
    else
      (lib/"lumn").install "lumn.so"
      (share/"lumn").install "lumn.bash"
    end
  end

  def caveats
    <<~EOS
      Add this line to the end of your ~/.bashrc:
        [[ -f "#{HOMEBREW_PREFIX}/share/lumn/lumn.bash" ]] && source "#{HOMEBREW_PREFIX}/share/lumn/lumn.bash"

      On macOS, make sure you are running Homebrew's Bash 5+ (#{HOMEBREW_PREFIX}/bin/bash),
      not Apple's bundled Bash 3.2 (/bin/bash).
    EOS
  end

  test do
    assert_predicate lib/"lumn/lumn.so", :exist?
    assert_predicate share/"lumn/lumn.bash", :exist?
  end
end
