// Text recognition for herdr-declare: a PNG on stdin, JSON lines out (pixel coordinates, origin top left).
import Foundation
import ImageIO
import Vision

let data = FileHandle.standardInput.readDataToEndOfFile()
guard let src = CGImageSourceCreateWithData(data as CFData, nil),
      let img = CGImageSourceCreateImageAtIndex(src, 0, nil) else {
    FileHandle.standardError.write("ocr: stdin is not an image\n".data(using: .utf8)!)
    exit(2)
}
let W = Double(img.width), H = Double(img.height)
let req = VNRecognizeTextRequest()
req.recognitionLevel = .accurate
req.usesLanguageCorrection = false
req.recognitionLanguages = ["en-US"]
do {
    try VNImageRequestHandler(cgImage: img, options: [:]).perform([req])
} catch {
    FileHandle.standardError.write("ocr: \(error)\n".data(using: .utf8)!)
    exit(3)
}

func box(_ r: CGRect) -> [Double] {
    [(r.minX * W).rounded(), ((1 - r.maxY) * H).rounded(), (r.width * W).rounded(), (r.height * H).rounded()]
}

var lines: [[String: Any]] = []
for obs in (req.results ?? []) {
    guard let cand = obs.topCandidates(1).first else { continue }
    let s = cand.string
    var words: [[String: Any]] = []
    var i = s.startIndex
    while i < s.endIndex {
        if s[i] == " " { i = s.index(after: i); continue }
        var j = i
        while j < s.endIndex && s[j] != " " { j = s.index(after: j) }
        if let r = try? cand.boundingBox(for: i..<j) {
            words.append(["s": s.distance(from: s.startIndex, to: i), "e": s.distance(from: s.startIndex, to: j), "box": box(r.boundingBox)])
        }
        i = j
    }
    lines.append(["text": s, "box": box(obs.boundingBox), "words": words])
}
let out = try JSONSerialization.data(withJSONObject: ["width": Int(W), "height": Int(H), "lines": lines])
FileHandle.standardOutput.write(out)
