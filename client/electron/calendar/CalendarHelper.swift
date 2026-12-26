import Foundation
import EventKit

// One operation per child. No arguments, event data, URLs or parser diagnostics in logs.
func finish(_ object: Any) -> Never {
    guard let data = try? JSONSerialization.data(withJSONObject: object), data.count <= 12_000_000 else { exit(1) }
    FileHandle.standardOutput.write(data)
    exit(0)
}

// Use the system's streaming parser. Only the response fields used by DAV/EWS are returned.
final class Reader: NSObject, XMLParserDelegate {
    var stack = [NSMutableDictionary]()
    var root: NSMutableDictionary?
    var budget = 40000
    func parser(_ parser: XMLParser, didStartElement name: String, namespaceURI: String?,
                qualifiedName: String?, attributes attrs: [String: String]) {
        budget -= 1
        guard budget >= 0, stack.count < 40 else { parser.abortParsing(); return }
        let element: NSMutableDictionary = ["name": name, "children": NSMutableArray(), "attrs": attrs]
        if let parent = stack.last { (parent["children"] as? NSMutableArray)?.add(element) }
        else { root = element }
        stack.append(element)
    }
    func parser(_ parser: XMLParser, foundCharacters text: String) {
        guard let current = stack.last else { return }
        if current["text"] == nil { current["text"] = NSMutableString() }
        (current["text"] as? NSMutableString)?.append(text)
    }
    func parser(_ parser: XMLParser, foundCDATA data: Data) {
        self.parser(parser, foundCharacters: String(decoding: data, as: UTF8.self))
    }
    func parser(_ parser: XMLParser, didEndElement name: String, namespaceURI: String?, qualifiedName: String?) {
        guard stack.popLast() != nil else { parser.abortParsing(); return }
    }
}
func xml(_ text: String) -> Never {
    guard !text.contains("<!DOCTYPE"), !text.contains("<!ENTITY"), !text.contains("\0") else { exit(1) }
    let reader = Reader(), parser = XMLParser(data: Data(text.utf8))
    parser.shouldProcessNamespaces = true
    parser.shouldResolveExternalEntities = false
    parser.externalEntityResolvingPolicy = .never
    parser.delegate = reader
    guard parser.parse(), reader.stack.isEmpty, let result = reader.root else { exit(1) }
    finish(result)
}
func granted() -> Bool {
    let status = EKEventStore.authorizationStatus(for: .event)
    if #available(macOS 14.0, *) { return status == .fullAccess }
    return status == .authorized
}
func calendar(_ job: [String: Any]) -> Never {
    let store = EKEventStore()
    if !granted(), job["action"] as? String == "connect" {
        let done = DispatchSemaphore(value: 0)
        if #available(macOS 14.0, *) {
            store.requestFullAccessToEvents { _,_ in done.signal() }
        } else {
            store.requestAccess(to: .event) { _,_ in done.signal() }
        }
        _ = done.wait(timeout: .now() + 115)
    }
    guard granted() else { finish(["error": "permission"]) }
    let calendars = store.calendars(for: .event)
    if job["action"] as? String != "events" {
        finish(calendars.map { ["id": $0.calendarIdentifier, "name": $0.source.title + " · " + $0.title] })
    }
    guard let selected = job["id"] as? String, let target = calendars.first(where: { $0.calendarIdentifier == selected }),
          let from = job["from"] as? Double, let to = job["to"] as? Double, to > from, to - from <= 200 * 86400000
    else { finish(["error": "changed"]) }
    let predicate = store.predicateForEvents(withStart: Date(timeIntervalSince1970: from/1000),
        end: Date(timeIntervalSince1970: to/1000), calendars: [target])
    var events = [[String: Any]]()
    let date = DateFormatter()
    date.locale = Locale(identifier: "en_US_POSIX")
    date.dateFormat = "yyyy-MM-dd"
    store.enumerateEvents(matching: predicate) { item, stop in
        if events.count >= 1001 { stop.pointee = true; return }
        guard item.status != .canceled, let start = item.startDate, let end = item.endDate else { return }
        date.timeZone = item.timeZone ?? .current
        let time: [String: Any] = item.isAllDay
            ? ["allDay": true, "from": date.string(from: start), "to": date.string(from: max(start, end.addingTimeInterval(-1)))]
            : ["allDay": false, "from": Int(start.timeIntervalSince1970*1000), "to": Int(end.timeIntervalSince1970*1000)]
        events.append(["key": item.calendarItemIdentifier + String(start.timeIntervalSince1970),
            "title": String((item.title ?? "").prefix(256)), "place": String((item.location ?? "").prefix(200)),
            "time": time, "repeats": item.hasRecurrenceRules || item.isDetached])
    }
    guard granted() else { finish(["error": "permission"]) }
    finish(events)
}
let data = FileHandle.standardInput.readDataToEndOfFile()
guard let job = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { exit(1) }
if let text = job["xml"] as? String { xml(text) }
calendar(job)
