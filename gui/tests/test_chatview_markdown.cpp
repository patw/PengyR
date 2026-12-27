#include <QApplication>
#include <QString>
#include <QJsonObject>
#include <QScrollBar>
#include <QDir>
#include <QFile>
#include <QImage>
#include <QDialog>
#include <QLabel>
#include <QMouseEvent>
#include <QTemporaryDir>
#include "../imagesave.h"
#include <QUrl>
#include <iostream>
#include "../chatview.h"
#include <QScrollBar>
#include <QAbstractTextDocumentLayout>
#include <QThread>
#include <QAbstractSlider>
#include <QWheelEvent>
#include <QDateTime>

static void requireContains(const QString& haystack, const QString& needle, const char* label) {
    if (!haystack.contains(needle)) {
        std::cerr << "FAIL: " << label << "\nExpected to contain: "
                  << needle.toStdString() << "\nGot:\n"
                  << haystack.toStdString() << std::endl;
        std::exit(1);
    }
}

static void requireNotContains(const QString& haystack, const QString& needle, const char* label) {
    if (haystack.contains(needle)) {
        std::cerr << "FAIL: " << label << "\nExpected NOT to contain: "
                  << needle.toStdString() << "\nGot:\n"
                  << haystack.toStdString() << std::endl;
        std::exit(1);
    }
}

static void requireEqual(const QString& got, const QString& want, const char* label) {
    if (got != want) {
        std::cerr << "FAIL: " << label << "\nExpected:\n"
                  << want.toStdString() << "\nGot:\n"
                  << got.toStdString() << std::endl;
        std::exit(1);
    }
}

int main(int argc, char** argv) {
    QApplication app(argc, argv);
    ChatView view;
    // The transcript must never claim a drop meant for the composer.  A read-only
    // QTextBrowser declines drops today, but that is Qt-internal behaviour, so the
    // flag is turned off explicitly.
    if (view.acceptDrops()) {
        std::cerr << "FAIL: transcript claims drops" << std::endl;
        return 1;
    }

    // Role labels: the view appends no glyph of its own, so the shipped defaults
    // carry theirs, a derived label is drawn verbatim, and a label is
    // config-sourced text that must be escaped.
    {
        const QString userGlyph = QString::fromUtf8("\xf0\x9f\xa7\x91");
        const QString botGlyph = QString::fromUtf8("\xf0\x9f\xa4\x96");
        ChatView labelled;
        labelled.appendMessageText("user", "hi");
        labelled.appendMessageText("assistant", "hello");
        // The label lives inside a turn wrapper and a header line, so the markup
        // between the class and the label text is no longer nothing -- match the
        // header's role class and the label span, not an adjacency a wrapper or
        // a timestamp would break.
        requireContains(labelled.testBuildHtml(),
                        QString("class='role-label'>You %1</span>").arg(userGlyph),
                        "default human label carries its glyph");
        requireContains(labelled.testBuildHtml(),
                        QString("class='role-label'>Pengy %1</span>").arg(botGlyph),
                        "default agent label carries its glyph");
        requireContains(labelled.testBuildHtml(), "role-header role-user",
                        "the human header carries its role class");
        requireContains(labelled.testBuildHtml(), "role-header role-assistant",
                        "the agent header carries its role class");
        labelled.applyIdentity("Pat", "Pengy (behopc)");
        // Exactly the strings handed in: nothing appended, so an emoji-free
        // label is a settings edit, not a code edit.
        requireContains(labelled.testBuildHtml(), "class='role-label'>Pat</span>",
                        "human label drawn verbatim");
        requireContains(labelled.testBuildHtml(), "class='role-label'>Pengy (behopc)</span>",
                        "agent label drawn verbatim");
        requireNotContains(labelled.testBuildHtml(), userGlyph, "no glyph is appended by the view");
        requireNotContains(labelled.testBuildHtml(), botGlyph, "no glyph is appended by the view");
        // Glyph-first and glyph-free are both expressible in the string.
        labelled.applyIdentity(QString("%1 Pat").arg(userGlyph), "Pengy");
        requireContains(labelled.testBuildHtml(),
                        QString("class='role-label'>%1 Pat</span>").arg(userGlyph),
                        "glyph-first label works");
        labelled.applyIdentity("<b>Pat</b>", "Assistant");
        requireNotContains(labelled.testBuildHtml(), "class='role-label'><b>Pat",
                           "label is HTML-escaped, not injected");
        requireContains(labelled.testBuildHtml(), "&lt;b&gt;Pat",
                        "escaped label still renders");
    }

    // Timestamps: drawn on the role header line when the message carries one,
    // absent entirely when it does not (every message written before the field
    // existed). A timestamp is a display string, never a link or markup.
    {
        const QString today = QDateTime::currentDateTime().toString(QStringLiteral("yyyy-MM-dd"));
        ChatView v;
        QJsonObject user;
        user["content"] = "hi";
        user["ts"] = today + "T09:30:00";
        v.appendMessage("user", user);
        QJsonObject assistant;
        assistant["content"] = "hello";
        assistant["ts"] = today + "T09:31:05";
        v.appendMessage("assistant", assistant);
        const QString html = v.testBuildHtml();
        // Today's messages show the clock time, not the date: a column of
        // repeated dates is noise within one sitting.
        requireContains(html, ">09:30<", "today's user turn shows HH:mm");
        requireContains(html, ">09:31<", "today's assistant turn shows HH:mm");
        requireNotContains(html, today, "today's date is not repeated");
        requireContains(html, "class='role-time'", "timestamp has its own class");
        // A timestamp is not a turn of its own: it does not open a wrapper.
        requireContains(html, "class='role-header'", "header line carries the timestamp");

        // An older message carries its date, because "09:30" alone would lie.
        ChatView old;
        QJsonObject yesterday;
        yesterday["content"] = "hi";
        yesterday["ts"] = "2026-11-15T14:02:00";
        old.appendMessage("user", yesterday);
        requireContains(old.testBuildHtml(), "Nov 15 14:02", "an older turn carries its date");

        // No ts (pre-existing chats) renders exactly the old label-only header.
        ChatView bare;
        bare.appendMessageText("user", "hi");
        const QString bareHtml = bare.testBuildHtml();
        requireContains(bareHtml, "class='role-label'>", "label still drawn without a ts");
        // `class='role-time'` (the rendered element), not the bare `role-time`,
        // which the stylesheet always mentions.
        requireNotContains(bareHtml, "class='role-time'", "no timestamp element when there is no ts");

        // Junk must not be trusted into the document.
        ChatView junk;
        QJsonObject odd;
        odd["content"] = "hi";
        odd["ts"] = "<script>alert(1)</script>";
        junk.appendMessage("user", odd);
        requireNotContains(junk.testBuildHtml(), "<script>", "a malformed ts is escaped, not injected");

        // The cache must agree with a cold render, timestamps included.
        requireEqual(v.testBuildHtml(), v.testBuildHtmlCold(), "cached == cold (timestamps)");
    }

    // Empty and assistant-first transcripts must not emit unmatched wrappers
    // or draw a separator before the first user-led exchange.
    {
        ChatView v;
        requireNotContains(v.testBuildHtml(), "</div>", "empty transcript has no closing div");
        v.appendMessageText("assistant", "earlier reply");
        const QString assistantOnly = v.testBuildHtml();
        requireNotContains(assistantOnly, "<div class='turn", "assistant alone opens no turn");
        requireEqual(QString::number(assistantOnly.count("<div")),
                     QString::number(assistantOnly.count("</div>")), "assistant-only divs balance");
        v.appendMessageText("user", "first question");
        const QString html = v.testBuildHtml();
        requireContains(html, "<div class='turn turn-first'>", "first user opens first turn");
        requireNotContains(html, "<hr class='turn-rule'>", "no rule before first turn");
        requireEqual(QString::number(html.count("<div")),
                     QString::number(html.count("</div>")), "assistant-first divs balance");
    }

    // Turn separation: each user message opens a wrapper, and everything the
    // reply consists of stays inside it, so an exchange reads as one unit.
    {
        ChatView v;
        QJsonObject user;
        user["content"] = "first";
        user["ts"] = "2026-12-01T09:00:00";
        v.appendMessage("user", user);
        QJsonObject assistant;
        assistant["content"] = "reply one";
        assistant["ts"] = "2026-12-01T09:00:02";
        v.appendMessage("assistant", assistant);
        QJsonObject second;
        second["content"] = "second";
        second["ts"] = "2026-12-01T09:05:00";
        v.appendMessage("user", second);
        const QString html = v.testBuildHtml();

        // Two turns for two user messages -- not one per message.
        requireEqual(QString::number(html.count("<div class='turn turn-first'>")), "1",
                     "exactly one first-turn wrapper");
        requireEqual(QString::number(html.count("<div class='turn'>")), "1",
                     "the second turn opens a plain wrapper");
        // The assistant reply did NOT open its own turn. Matched on the opening
        // tags, not on `class='turn`, which would also count the `turn-rule` hr.
        requireEqual(QString::number(html.count("<div class='turn turn-first'>")
                                    + html.count("<div class='turn'>")), "2",
                     "one wrapper per exchange");

        // The nesting, which is the whole point: the assistant reply must fall
        // between the two wrappers, not after both. A per-message wrapper would
        // put the reply outside the turn and pass a bare count check.
        const int firstTurn = html.indexOf("<div class='turn turn-first'>");
        const int reply = html.indexOf("reply one");
        const int secondTurn = html.indexOf("<div class='turn'>");
        const int secondMsg = html.indexOf("second");
        requireContains(html, "reply one", "the reply is rendered");
        if (!(firstTurn >= 0 && firstTurn < reply && reply < secondTurn && secondTurn < secondMsg))
            std::cerr << "FAIL: turn nesting\nfirst=" << firstTurn << " reply=" << reply
                      << " secondTurn=" << secondTurn << " secondMsg=" << secondMsg << std::endl,
            std::exit(1);
        // The turn wrapper is closed before the next one opens, and the rule
        // between them is what makes the boundary visible. Checked as a
        // sequence, not by counting closers: the assistant's own content div
        // also closes there, so a count would be 2, not 1.
        requireContains(html.mid(secondTurn - 28, 28), "</div><hr class='turn-rule'>",
                        "the previous turn closes into a separator rule");
        // Exactly one wrapper is open at a time, so the assistant reply is
        // inside a turn rather than between two of them.
        requireEqual(QString::number(html.left(reply).count("<div class='turn")), "1",
                     "only the first turn is open when the reply renders");
        requireEqual(QString::number(html.left(reply).count("<div class='turn turn-first'>")), "1",
                     "and it is the first turn");

        // The first turn drops its top rule; the second is preceded by one, which
        // is the visible boundary between exchanges.
        requireContains(html, ".turn-rule { margin", "a separator rule class exists");
        requireEqual(QString::number(html.count("<hr class='turn-rule'>")), "1",
                     "exactly one rule for two turns");
        // Nothing before the first turn: the rule count equals the turn count
        // minus one. (`<hr>` alone is too loose a needle -- the stylesheet
        // comment and the markdown renderer both mention it.)
        requireEqual(QString::number(html.count("<div class='turn")), "2",
                     "two turns");
        requireEqual(QString::number(html.count("<hr class='turn-rule'>")), "1",
                     "turns - 1 rules");

        // Div balance: every opened wrapper is closed, so nothing after the
        // transcript is swallowed by a wrapper left open.
        const int opens = html.count("<div");
        const int closes = html.count("</div>");
        requireEqual(QString::number(opens), QString::number(closes), "div tags balance");
        requireEqual(v.testBuildHtml(), v.testBuildHtmlCold(), "cached == cold (turns)");
    }
    {
        QTemporaryDir temp;
        const QString image = temp.filePath("wide.png");
        if (!QImage(1000, 500, QImage::Format_RGB32).save(image)) std::exit(1);
        ChatView v;
        v.resize(700, 600);
        v.show();
        v.appendMessageText("assistant", "![Picture](" + QUrl::fromLocalFile(image).toString() + ")");
        QApplication::processEvents();
        requireEqual(v.testImageAt(QPoint(100, 60)), QUrl::fromLocalFile(image).toString(), "image hit");
        requireEqual(v.testImageAt(QPoint(630, 60)), "", "outside image");
        v.testOpenImagePreview(QUrl::fromLocalFile(image).toString());
        auto* preview = v.findChild<QDialog*>("pengyImagePreview");
        if (!preview || !preview->isVisible()) std::exit(1);
        auto* picture = preview->findChild<QLabel*>("pengyImagePreviewPicture");
        if (!picture || picture->pixmap().width() <= 600) std::exit(1);
        QMouseEvent click(QEvent::MouseButtonPress, QPointF(5, 5), Qt::LeftButton,
                          Qt::LeftButton, Qt::NoModifier);
        QApplication::sendEvent(preview, &click);
        if (preview->isVisible()) std::exit(1);
        v.testOpenImagePreview(QUrl::fromLocalFile(temp.filePath("missing.png")).toString());
        if (preview->isVisible()) std::exit(1);
    }

    // Save full-size attachment bytes rather than thumbnail or 600px inline image.
    {
        QTemporaryDir temp;
        const QString thumb = temp.filePath("thumbnail-256-v1.jpg");
        const QString display = temp.filePath("image-display-v1.jpg");
        if (!QImage(100, 50, QImage::Format_RGB32).save(thumb)
            || !QImage(900, 450, QImage::Format_RGB32).save(display)) std::exit(1);
        const SavableImage saved = imageBytesForSave(QUrl::fromLocalFile(thumb).toString(), {});
        QFile file(display);
        if (!file.open(QIODevice::ReadOnly) || saved.bytes != file.readAll()
            || saved.name != "image-display-v1.jpg") std::exit(1);
        const QByteArray bytes = saved.bytes;
        QMap<QString, QByteArray> cache{{"https://example.org/pic?x=1", bytes}};
        if (imageBytesForSave("https://example.org/pic?x=1", cache).bytes != bytes
            || imageBytesForSave("https://example.org/pic?x=1", {}).isValid()
            || imageBytesForSave("data:image/jpeg;base64," + QString::fromLatin1(bytes.toBase64()), {}).bytes != bytes)
            std::exit(1);
    }

    QString unordered = view.testMarkdownToHtml("- one\n- two");
    requireContains(unordered, "<ul>", "unordered list opens");
    requireContains(unordered, "<li>one</li>", "unordered list item one");
    requireContains(unordered, "<li>two</li>", "unordered list item two");
    requireContains(unordered, "</ul>", "unordered list closes");

    QString ordered = view.testMarkdownToHtml("1. first\n2. second");
    requireContains(ordered, "<ol>", "ordered list opens");
    requireContains(ordered, "<li>first</li>", "ordered list item first");
    requireContains(ordered, "<li>second</li>", "ordered list item second");
    requireContains(ordered, "</ol>", "ordered list closes");

    // A blank line between items makes a list "loose"; it must not split
    // into separate lists (each ordered list would restart at 1).
    QString looseOrdered = view.testMarkdownToHtml("1. Red\n\n2. Green\n\n3. Blue");
    requireEqual(QString::number(looseOrdered.count("<ol>")), "1", "loose ordered list is one <ol>");
    requireEqual(QString::number(looseOrdered.count("<li>")), "3", "loose ordered list keeps all items");
    requireContains(looseOrdered, "<li>Red</li>", "loose ordered item Red");
    requireContains(looseOrdered, "<li>Green</li>", "loose ordered item Green");
    requireContains(looseOrdered, "<li>Blue</li>", "loose ordered item Blue");
    QString looseUnordered = view.testMarkdownToHtml("- Red\n\n- Green");
    requireEqual(QString::number(looseUnordered.count("<ul>")), "1", "loose unordered list is one <ul>");
    requireEqual(QString::number(looseUnordered.count("<li>")), "2", "loose unordered list keeps all items");
    // Negative control: a following paragraph must still close the list.
    QString afterLoose = view.testMarkdownToHtml("1. Red\n\n2. Green\n\nafter");
    requireContains(afterLoose, "</ol>\n<p>after</p>", "paragraph after loose ordered list closes it");

    QString quote = view.testMarkdownToHtml("> quoted\n> continued");
    requireContains(quote, "<blockquote>", "blockquote opens");
    requireContains(quote, "quoted", "blockquote content");
    requireContains(quote, "continued", "blockquote continuation");
    requireContains(quote, "</blockquote>", "blockquote closes");

    QString hr = view.testMarkdownToHtml("before\n\n---\n\nafter");
    requireContains(hr, "<hr>", "horizontal rule");

    QString code = view.testMarkdownToHtml("```rust\nfn main() {}\n```");
    requireContains(code, "class='code-lang'>rust</div>", "code language label");
    requireContains(code, "<pre><code>", "code block opens");
    requireContains(code, "main() {}", "code block content");
    requireContains(code, "<span style='color:", "code block keyword is highlighted");
    requireContains(code, ">fn</span>", "rust keyword fn is highlighted");

    QString pyCode = view.testMarkdownToHtml("```python\n# a comment\nx = 42\ns = \"hi\"\n```");
    requireContains(pyCode, ">42</span>", "python number is highlighted");
    requireContains(pyCode, "# a comment</span>", "python comment is highlighted");
    requireContains(pyCode, "&quot;hi&quot;</span>", "python string is highlighted");

    QString plainCode = view.testMarkdownToHtml("```\nplain text, no language\n```");
    requireContains(plainCode, "<pre><code>plain text, no language", "unlabeled code block is left unhighlighted");

    QString table = view.testMarkdownToHtml("| A | B |\n|---|---|\n| 1 | 2 |");
    requireContains(table, "<table", "table renders");
    requireContains(table, "<th>A</th>", "table header");
    requireContains(table, "<td>1</td>", "table cell");

    // ── render cache ────────────────────────────────────────────────────
    // ── Local file images ───────────────────────────────────────────────
    // Verify the precise file:/// form emitted by the image skills reaches
    // ChatView's resource loader and decodes the supplied PNG.
    {
        const QString imagePath = QDir::homePath()
            + "/Pictures/even-weirder-elephants-zoom-background.png";
        if (QFile::exists(imagePath)) {
            ChatView v;
            const QUrl fileUrl = QUrl::fromLocalFile(imagePath);
            const QVariant imageValue = v.testLoadImage(fileUrl);
            if (!imageValue.canConvert<QImage>() || imageValue.value<QImage>().isNull()) {
                std::cerr << "FAIL: file:/// local image loads: "
                          << fileUrl.toString().toStdString() << std::endl;
                return 1;
            }
            const QString rawHtml = v.testMarkdownToHtml(
                QString("<img src=\"%1\" alt=\"local image\">").arg(fileUrl.toString()));
            requireContains(rawHtml, QString("src=\"%1\"").arg(fileUrl.toString()),
                            "raw HTML image source has literal quotes");
            requireContains(rawHtml, fileUrl.toString(), "raw HTML file URL survives markdown");
            v.appendMessageText("assistant",
                QString("<img src=\"%1\" alt=\"local image\">").arg(fileUrl.toString()));
            app.processEvents();
            const QVariant documentImage = v.document()->resource(
                QTextDocument::ImageResource, fileUrl);
            if (!documentImage.canConvert<QImage>() || documentImage.value<QImage>().isNull()) {
                std::cerr << "FAIL: rendered document resolves file:/// image: "
                          << fileUrl.toString().toStdString() << std::endl;
                return 1;
            }
        }
    }

    // buildHtml() memoises per-message HTML. Every path that changes a
    // message's rendering must invalidate its entry, so a cached render must
    // always equal a cold one.
    {
        ChatView v;

        v.appendMessageText("user", "hello **world**", false);
        QJsonObject asst;
        asst["content"] = QString("```python\nprint(1)\n```");
        asst["reasoning_content"] = QString("head\nTAIL-LINE");
        v.appendMessage("assistant", asst, false);
        requireEqual(v.testBuildHtml(), v.testBuildHtmlCold(), "cached == cold (user+assistant)");
        requireEqual(QString::number(v.testCacheSize()), "2", "cache tracks appends");

        QJsonObject req;
        req["tool_call_id"] = "t1";
        req["name"] = "read_file";
        req["args"] = QJsonObject{{"path", "/x"}};
        v.appendMessage("tool_request", req, false);
        requireContains(v.testBuildHtml(), "running", "pending tool shows (running...)");

        QJsonObject res;
        res["tool_call_id"] = "t1";
        res["content"] = QString("SECRET-PAYLOAD");
        res["declined"] = false;
        v.appendMessage("tool_result", res, false);
        QString afterResult = v.testBuildHtml();
        requireNotContains(afterResult, "running", "tool result clears (running...)");
        requireEqual(afterResult, v.testBuildHtmlCold(), "cached == cold (after tool result)");

        v.testBuildHtml();  // warm while collapsed
        v.testExpandTool("t1");
        requireContains(v.testBuildHtml(), "SECRET-PAYLOAD", "tool expand shows result");
        requireEqual(v.testBuildHtml(), v.testBuildHtmlCold(), "cached == cold (tool expanded)");

        v.testBuildHtml();  // warm while collapsed
        v.testExpandReasoning(1);
        requireContains(v.testBuildHtml(), "TAIL-LINE", "reasoning expand shows full text");

        // A theme swap rebuilds the highlighter colours, so cached code blocks
        // are stale even though no message content changed.
        v.testBuildHtml();
        v.applyTheme(makeTheme("dark", "default"), 100);
        requireEqual(v.testBuildHtml(), v.testBuildHtmlCold(), "cached == cold (after theme change)");

        v.clear();
        requireEqual(QString::number(v.testCacheSize()), "0", "clear resets cache");
    }

    // ── harness cards (notice / error) ────────────────────────────────
    // Neither is an assistant turn: each renders on its own highlighted surface,
    // without the "Assistant" label they used to carry.
    {
        struct Card { const char* role; const char* text; const char* cls;
                      const char* bg; const char* fg; };
        const Card cards[] = {
            {"notice", "Context recovery — full history retained.", "notice-card", "#cff4fc", "#055160"},
            {"error",  "Error: API error (HTTP 500): boom",        "error-card",  "#f8d7da", "#58151c"},
        };
        for (const Card& c : cards) {
            ChatView v;
            // Pin the theme so the resolved CSS colours are deterministic (the
            // buildCss placeholder chain is positional; a bad index would show
            // up here as a wrong or missing colour).
            v.applyTheme(makeTheme("light", "default"), 100);
            v.appendMessage(c.role, QString::fromUtf8(c.text), false);
            const QString html = v.testBuildHtml();
            requireContains(html, QString("<div class='%1'>").arg(c.cls), "card renders as its own surface");
            requireContains(html, QString::fromUtf8(c.text), "card text present");
            requireContains(html, c.bg, "card bg colour resolved in CSS");
            requireContains(html, c.fg, "card fg colour resolved in CSS");
            requireNotContains(html, "class='role-assistant'", "card is not labelled Assistant");
            requireNotContains(html, "&#x1F916; Assistant", "card carries no assistant header");
            requireEqual(html, v.testBuildHtmlCold(), "cached == cold (card)");
        }
    }

    // ── following the feed (regression: "bounces back up to old history") ───
    // setHtml() replaces the whole document: Qt resets the bar, moves the
    // maximum over several layout passes, and reports valueChanged() for moves
    // of its own. Reading intent out of that geometry is what stranded the view
    // mid-history while output kept arriving. Intent now comes from real input
    // events only (wheel / keys / scrollbar), and the reading spot is held by
    // document position. These drive the widget the way a person does, because
    // a programmatic setValue() must NOT read as a scroll.
    {
        ChatView v;
        v.resize(400, 600);
        v.show();
        for (int i = 0; i < 60; ++i)
            v.appendMessageText("assistant", QString("line %1 ").arg(i).repeated(20), false);
        v.renderNow();
        for (int i = 0; i < 4; ++i) app.processEvents();

        auto* sb = v.verticalScrollBar();
        auto settle = [&app](int rounds = 4) {
            for (int i = 0; i < rounds; ++i) app.processEvents();
        };
        auto wheel = [&app, &v](int notches) {
            QPointF pos(20, 20);
            QWheelEvent event(pos, v.viewport()->mapToGlobal(QPoint(20, 20)),
                              QPoint(0, 0), QPoint(0, 120 * notches),
                              Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
            QApplication::sendEvent(v.viewport(), &event);
        };

        requireEqual(v.testFollow() ? "true" : "false", "true", "follow starts on");
        requireEqual(QString::number(sb->value()), QString::number(sb->maximum()),
                     "loaded chat starts at the end");

        // New output keeps the view on the last line.
        for (int n = 0; n < 3; ++n) {
            v.appendMessageText("assistant", QString("chunk %1 ").arg(n).repeated(40));
            settle();
            if (sb->value() != sb->maximum()) {
                std::cerr << "FAIL: did not stay pinned to the end\nvalue=" << sb->value()
                          << " max=" << sb->maximum() << std::endl;
                std::exit(1);
            }
        }

        // A scroll the user did not make (what setHtml() / relayout do) must not
        // clear the follow flag — that was the bug.
        sb->setValue(0);
        settle();
        requireEqual(v.testFollow() ? "true" : "false", "true", "programmatic scroll keeps following");
        v.appendMessageText("assistant", QString("more output ").repeated(40));
        settle();
        if (sb->value() != sb->maximum()) {
            std::cerr << "FAIL: programmatic scroll stranded the view\nvalue=" << sb->value()
                      << " max=" << sb->maximum() << std::endl;
            std::exit(1);
        }

        // A wheel notch towards older output stops following.
        wheel(+3);
        settle();
        requireEqual(v.testFollow() ? "true" : "false", "false", "wheel up stops following");

        // …and the reading spot then holds still while output arrives.
        const int reading = sb->value();
        for (int n = 0; n < 4; ++n) {
            v.appendMessageText("assistant", QString("while reading %1 ").arg(n).repeated(40));
            settle();
            if (sb->value() != reading) {
                std::cerr << "FAIL: view drifted while reading\n" << reading << " -> "
                          << sb->value() << std::endl;
                std::exit(1);
            }
        }

        // Back at the bottom: "give me the live feed again".
        sb->triggerAction(QAbstractSlider::SliderToMaximum);
        settle();
        requireEqual(v.testFollow() ? "true" : "false", "true", "bottom resumes following");
        if (sb->value() != sb->maximum()) {
            std::cerr << "FAIL: resuming did not reach the end\nvalue=" << sb->value()
                      << " max=" << sb->maximum() << std::endl;
            std::exit(1);
        }
        v.appendMessageText("assistant", QString("live again ").repeated(40));
        settle();
        if (sb->value() != sb->maximum()) {
            std::cerr << "FAIL: did not follow after resuming\nvalue=" << sb->value()
                      << " max=" << sb->maximum() << std::endl;
            std::exit(1);
        }

        // A scrollbar trough click upwards also stops following.
        sb->triggerAction(QAbstractSlider::SliderPageStepSub);
        settle();
        requireEqual(v.testFollow() ? "true" : "false", "false", "page-up click stops following");

        // Holding the thumb defers the rebuild so the drag is not fought.
        v.verticalScrollBar()->sliderPressed();
        v.appendMessageText("assistant", QString("arrives mid-drag ").repeated(40));
        requireEqual(v.testRenderPending() ? "true" : "false", "true", "drag defers the render");
        v.verticalScrollBar()->sliderReleased();
        settle();
        requireEqual(v.testRenderPending() ? "true" : "false", "false", "release catches up");

        // ── burst: several renders before the deferred scroll work runs ──────
        // A real turn emits cards back to back. render() used to re-read the
        // viewport for each one, but setHtml() had already reset the bar, so the
        // anchor became the document start and the view jumped to the very top.
        {
            ChatView b;
            b.resize(400, 600);
            b.show();
            for (int i = 0; i < 40; ++i)
                b.appendMessageText("assistant", QString("line %1 ").arg(i).repeated(20), false);
            b.renderNow();
            auto settleB = [&app](int rounds = 6) {
                for (int i = 0; i < rounds; ++i) app.processEvents();
            };
            settleB();
            auto* sbb = b.verticalScrollBar();
            // A real wheel notch, so the setup does not depend on when Qt applies
            // an action triggered from code.
            QPointF pos(20, 20);
            QWheelEvent up(pos, b.viewport()->mapToGlobal(QPoint(20, 20)),
                           QPoint(0, 0), QPoint(0, 120 * 6),
                           Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
            QApplication::sendEvent(b.viewport(), &up);
            settleB();
            const int reading = sbb->value();
            if (reading <= 0 || reading >= sbb->maximum()) {
                std::cerr << "FAIL: could not scroll back to set up the burst test (value="
                          << reading << " max=" << sbb->maximum() << ")\n";
                std::exit(1);
            }
            for (int n = 0; n < 3; ++n) {
                QJsonObject req{{"tool_call_id", QString("b%1").arg(n)},
                                {"name", "bash"}, {"args", QJsonObject()}};
                b.appendMessage("tool_request", req);
                QJsonObject res{{"tool_call_id", QString("b%1").arg(n)},
                                {"content", QString("out\n").repeated(40)},
                                {"declined", false}};
                b.appendMessage("tool_result", res);
                b.appendMessageText("assistant", QString("narration %1 ").arg(n).repeated(30));
            }
            settleB();
            const int drift = sbb->value() - reading;
            if (sbb->value() == 0 || drift < -60 || drift > 60) {
                std::cerr << "FAIL: a burst of output moved the reading spot\n"
                          << "reading=" << reading << " after burst=" << sbb->value()
                          << " max=" << sbb->maximum() << "\n";
                std::exit(1);
            }
            requireEqual(b.testFollow() ? "true" : "false", "false", "burst keeps the mode");
        }

        // A hidden tab (another tab in front) keeps its place, or the end.
        v.hide();
        settle();
        v.appendMessageText("assistant", QString("produced while hidden ").repeated(40));
        settle();
        v.show();
        settle();
        requireEqual(v.testFollow() ? "true" : "false", "false", "hidden tab keeps the mode");
        requireEqual(v.testAnchorHeld() ? "true" : "false", "true", "hidden tab holds an anchor");

        v.clear();
        requireEqual(v.testFollow() ? "true" : "false", "true", "clear resets follow");
    }

    // Search jump: revealHits() marks the words in the hit messages only (not
    // labels or other messages), anchors the first, scrolls to it and stops
    // following; a later bottom-scroll queued by the tab opening must not
    // undo it; sending a message clears the marks and follows again.
    {
        ChatView v;
        v.resize(500, 300);
        QString filler;
        for (int i = 0; i < 60; ++i) filler += QString("paragraph %1\n\n").arg(i);
        v.appendMessageText("user", "first question", false, 0);
        v.appendMessageText("assistant", filler, false, 1);
        QJsonObject req{{"tool_call_id", "t"}, {"name", "glob"}, {"args", QJsonObject()}};
        v.appendMessage("tool_request", req, false);
        v.appendMessageText("assistant", "the NGINX & <b>answer</b>", false, 3);
        v.appendMessageText("user", "thanks nginx\n\n" + filler, false, 5);
        v.renderNow();  // queues a scroll-to-bottom, like opening a tab does
        v.show();

        if (!v.revealHits({3}, {"nginx", "&"})) { std::cerr << "FAIL: hit not found\n"; std::exit(1); }
        if (v.testHitMarks() != QList<int>{3}) { std::cerr << "FAIL: wrong messages marked\n"; std::exit(1); }
        const QString hit = v.testCachedHtml(3);
        requireContains(hit, "<a name='pengy-hit'></a>", "first hit is anchored");
        requireContains(hit, "<span class='search-hit'>NGINX</span>", "word marked case-insensitively");
        requireContains(hit, "<span class='search-hit'>&amp;</span>", "escaped word marked");
        requireNotContains(v.testCachedHtml(4), "search-hit", "other messages are not marked");
        requireNotContains(hit, "Assistant</span>", "label not marked");

        auto* sb = v.verticalScrollBar();
        for (int i = 0; i < 50 && (sb->value() == 0 || sb->value() == sb->maximum()); ++i) {
            QApplication::processEvents();
            QThread::msleep(5);
        }
        if (sb->value() == 0 || sb->value() == sb->maximum()) {
            std::cerr << "FAIL: did not scroll to the hit, value=" << sb->value()
                      << " max=" << sb->maximum() << std::endl;
            std::exit(1);
        }
        requireEqual(v.testFollow() ? "true" : "false", "false", "jump stops following");

        if (v.revealHits({42}, {"nginx"})) { std::cerr << "FAIL: redacted hit reported\n"; std::exit(1); }
        v.revealHits({3}, {"nginx"});
        v.appendMessageText("user", "next", true, 6);
        requireEqual(v.testFollow() ? "true" : "false", "true", "sending follows again");
        requireNotContains(v.testCachedHtml(3), "search-hit", "sending clears the marks");
    }

    // A reasoning-only assistant message (a tool-call round writes no
    // narration) must still draw its reasoning card. The live thinking card
    // used to collapse and then vanish the moment the round was persisted,
    // because the message had no content to render.
    {
        ChatView v;
        QJsonObject asst;
        asst["content"] = QString("");
        asst["reasoning_content"] = QString("THOUGHT-ONLY-HEAD\nsecond line of thinking");
        v.appendMessage("assistant", asst, false);
        const QString html = v.testBuildHtml();
        requireContains(html, "Reasoning", "reasoning-only message draws its card");
        requireContains(html, "THOUGHT-ONLY-HEAD", "reasoning-only message previews the thinking");
        requireEqual(html, v.testBuildHtmlCold(), "cached == cold (reasoning-only message)");

        // No content and no reasoning is still a blank card, as before.
        ChatView blank;
        QJsonObject empty;
        empty["content"] = QString("");
        blank.appendMessage("assistant", empty, false);
        const QString blankHtml = blank.testBuildHtml();
        requireNotContains(blankHtml.mid(blankHtml.indexOf("<body>")), "role-assistant",
                           "empty message renders nothing");
    }

    // A streaming flush must leave the bar on the real end of the document. The
    // scrollbar's maximum is a guess until Qt's lazy layout finishes: settling
    // on it painted the window at the wrong place (or short of the end) and
    // then painted it again a tick later -- the streaming flash.
    {
        ChatView v;
        v.resize(500, 400);
        v.show();
        for (int i = 0; i < 60; ++i)
            v.appendMessageText("assistant", QString("line %1 ").arg(i).repeated(20), false);
        v.renderNow();
        for (int i = 0; i < 4; ++i) app.processEvents();
        auto* sb = v.verticalScrollBar();
        auto trueEnd = [&v]() {
            const int h = int(v.document()->documentLayout()->documentSize().height());
            return qMax(0, h - v.viewport()->height());
        };
        requireEqual(QString::number(sb->value()), QString::number(trueEnd()),
                     "loaded chat starts at the true end");
        for (int i = 0; i < 8; ++i) {
            v.streamAppendReasoning(QString("thinking chunk %1 with some words\n").arg(i));
            requireEqual(QString::number(sb->value()), QString::number(trueEnd()),
                         "a stream flush lands on the true end before any event loop turn");
            for (int k = 0; k < 3; ++k) app.processEvents();
            requireEqual(QString::number(sb->value()), QString::number(trueEnd()),
                         "a stream flush stays on the true end after the loop turns");
        }
    }

    // Regression: a previous turn's settled streaming markdown must never leak
    // into a later turn's thinking or initial streaming bubble.
    {
        ChatView v;
        v.appendMessageText("user", "first prompt", false);
        v.streamAppend("PREVIOUS-TURN-PARAGRAPH\n\nstill typing", false);
        const QString turn1Html = v.testBuildHtml();
        requireContains(turn1Html, "PREVIOUS-TURN-PARAGRAPH", "turn 1 committed block renders");
        v.streamDiscard(false);
        v.appendMessageText("assistant", "FINAL-TURN-1-REPLY", false);

        // Turn 2 starts with reasoning only (content is empty): the live bubble
        // must NOT show turn 1's committed HTML beneath the thinking card.
        v.appendMessageText("user", "second prompt", false);
        v.streamAppendReasoning("thinking about turn 2", false);
        const QString turn2ThinkingHtml = v.testBuildHtml();
        requireContains(turn2ThinkingHtml, "thinking about turn 2", "turn 2 thinking renders");
        requireNotContains(turn2ThinkingHtml, "PREVIOUS-TURN-PARAGRAPH",
                           "previous turn's committed HTML does not leak into turn 2 thinking");

        // Turn 2 starts streaming its first paragraph (before any blank line):
        // still no leak from turn 1.
        v.streamAppend("fresh turn 2 tail", false);
        const QString turn2TailHtml = v.testBuildHtml();
        requireContains(turn2TailHtml, "fresh turn 2 tail", "turn 2 tail renders");
        requireNotContains(turn2TailHtml, "PREVIOUS-TURN-PARAGRAPH",
                           "previous turn's committed HTML does not leak into turn 2 tail");
        requireEqual(turn2TailHtml, v.testBuildHtmlCold(), "cached == cold (turn 2 streaming)");
    }

    // Regression: dragging the scrollbar thumb emits actionTriggered(SliderMove)
    // on every mouse move; that must NOT end the drag and let streaming renders
    // rebuild the document under the user's pointer.
    {
        ChatView v;
        v.resize(400, 600);
        v.show();
        for (int i = 0; i < 60; ++i)
            v.appendMessageText("assistant", QString("line %1 ").arg(i).repeated(20), false);
        v.renderNow();
        for (int i = 0; i < 4; ++i) app.processEvents();

        auto* sb = v.verticalScrollBar();
        sb->sliderPressed();
        // Simulate dragging the thumb: Qt emits actionTriggered(SliderMove)
        // followed by sliderMoved(pos).
        sb->triggerAction(QAbstractSlider::SliderMove);
        sb->sliderMoved(sb->maximum() / 2);
        v.streamAppend("streaming while dragging");
        requireEqual(v.testRenderPending() ? "true" : "false", "true",
                     "SliderMove during thumb drag keeps deferring renders");
        sb->sliderReleased();
        for (int i = 0; i < 4; ++i) app.processEvents();
        requireEqual(v.testRenderPending() ? "true" : "false", "false",
                     "slider release flushes the deferred streaming render");
    }

    return 0;
}
