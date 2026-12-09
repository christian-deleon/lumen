class Lumn < Formula
  desc "Native Bash 5+ line-editor plugin with ghost autosuggestions, syntax highlighting, and inline fuzzy pickers"
  homepage "https://github.com/christian-deleon/lumn"
  version "0.1.0"
  license "MIT"

  head "https://github.com/christian-deleon/lumn.git", branch: "main"

  on_macos do
    on_arm do
      url "https://github.com/christian-deleon/lumn/releases/download/v#{version}/lumn-#{version}-darwin_aarch64.tar.gz"
      sha256 "fe01e32e9145e32d1472dc120b6b588535f6bdeef25e6c42044c097241875799"
    end
    on_intel do
      url "https://github.com/christian-deleon/lumn/releases/download/v#{version}/lumn-#{version}-darwin_x86_64.tar.gz"
      sha256 "6c1142b4b28be2e45d084c6bfc5f43f06968b953c89889b9680b96d97d6fbe54"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/christian-deleon/lumn/releases/download/v#{version}/lumn-#{version}-linux_aarch64.tar.gz"
      sha256 "b8c6e12d0bf042a73b7426d56f96189955d6ec08937ea37c4a817a6880930014"
    end
    on_intel do
      url "https://github.com/christian-deleon/lumn/releases/download/v#{version}/lumn-#{version}-linux_x86_64.tar.gz"
      sha256 "24fe7061d1651ff4e7033be40ce8383ebcc4886e8530f1d1aa2e5122e647d986"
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
