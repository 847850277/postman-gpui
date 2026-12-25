class PostmanG < Formula
  desc "Check and run HTTP requests and YAML workflows from the command line"
  homepage "https://github.com/847850277/postman-gpui"
  version "0.1.7"
  license "MIT"

  on_macos do
    url "https://github.com/847850277/postman-gpui/releases/download/v0.1.7/postman-g-macos-universal.tar.gz"
    sha256 "f763f8b34c002daf68bc468f0f4aee374f52c99a7e85a9f01f3cc3c11a5886dc"
  end

  on_linux do
    depends_on arch: :x86_64

    on_intel do
      url "https://github.com/847850277/postman-gpui/releases/download/v0.1.7/postman-g-linux-x86_64.tar.gz"
      sha256 "1916612f1ba1b81e76f8790e8b509b25d1583bc8503b539a0734747c6efb30ac"
    end
  end

  def install
    bin.install "postman-g"
  end

  test do
    assert_match "Usage: postman-g", shell_output("#{bin}/postman-g --help")
  end
end
