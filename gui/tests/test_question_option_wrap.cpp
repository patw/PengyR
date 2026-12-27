// The modal question dialog's options wrap, and still behave like options.
//
// Ported from kodekrash's question-option-wrap branch (github.com/kodekrash/PengyR).
//
// An option is a sentence ("Wipe the target and rebuild it  —  This destroys
// every partition..."). A plain QRadioButton draws its text on one line, so the
// dialog grew to the width of the longest option and put the rest behind a
// horizontal scrollbar. The fix is a QLabel inside the button, and the label is
// the part that can go subtly wrong:
//
//   * a sibling label beside the button is not clickable, so clicking an option
//     silently does nothing -- the row has to be the button
//   * a label with a default minimum width reports its longest word as its
//     minimum, which one long path or URL pushes past the dialog
//   * the button's own text is still what the caller reads back as the answer,
//     so it must not be cleared to make the drawing work
//
// These drive the real dialog the way MainWindow builds it, at a width the user
// would actually get, rather than asserting on a helper's arithmetic.
#include <QtTest>
#include <QApplication>
#include <QDialog>
#include <QGroupBox>
#include <QLabel>
#include <QRadioButton>
#include <QButtonGroup>
#include <QStyle>
#include <QVBoxLayout>
#include <QFontMetrics>
#include "wrappingradio.h"
#include "questionotherchoice.h"

namespace {

// One option long enough to need wrapping at any sane dialog width, and one with
// an unbreakable run in it -- the two things that break a naive label.
const QString kLongOption =
    optionText(QStringLiteral("Wipe the target and rebuild it"),
               QStringLiteral("This destroys every partition, including the recovery "
                              "partition, and re-runs kickstart from the LAN mirror. "
                              "Not reversible."));
const QString kPathOption =
    optionText(QStringLiteral("Restore a snapshot"),
               QStringLiteral("from /srv/backups/kraken/2026-12-04T031500Z/rootfs-images/"
                              "kraken-root-20261204.tar.zst"));

/// Every option label in the dialog, in layout order. dynamic_cast, not
/// qobject_cast: WrappingRadio deliberately has no Q_OBJECT, because it adds no
/// signals and a class AUTOMOC does not need is one that cannot break the build.
QList<QLabel*> optionLabels(QDialog* dlg) {
    QList<QLabel*> out;
    for (QRadioButton* r : dlg->findChildren<QRadioButton*>()) {
        if (auto* w = dynamic_cast<WrappingRadio*>(r))
            out.append(w->textLabel());
    }
    return out;
}

QList<QRadioButton*> options(QDialog* dlg) {
    QList<QRadioButton*> out;
    for (QRadioButton* r : dlg->findChildren<QRadioButton*>())
        if (dynamic_cast<WrappingRadio*>(r)) out.append(r);
    return out;
}

} // namespace

class TestQuestionOptionWrap : public QObject {
    Q_OBJECT

    // The dialog is modal and is built inside MainWindow::handleQuestionRequest,
    // which needs a live worker. So this builds the same option row the window
    // builds and checks the part that is ours, at a width the user gets.
    QDialog* buildDialog(const QStringList& texts) {
        auto* dlg = new QDialog;
        auto* group = new QGroupBox("Rebuild");
        auto* gl = new QVBoxLayout(group);
        for (const QString& t : texts) {
            auto* rb = new WrappingRadio(t);
            gl->addWidget(rb);
        }
        auto* outer = new QVBoxLayout(dlg);
        outer->addWidget(group);
        return dlg;
    }

private slots:
    /// The reason this exists: the option is drawn on more than one line.
    void aLongOptionWrapsInsteadOfWideningTheDialog() {
        QDialog* dlg = buildDialog({kLongOption});
        dlg->resize(520, 400);
        dlg->show();
        QVERIFY(QTest::qWaitForWindowExposed(dlg));

        const QList<QLabel*> labels = optionLabels(dlg);
        QCOMPARE(labels.size(), 1);
        QLabel* label = labels.first();
        QVERIFY2(label->wordWrap(), "the option label wraps");

        const int lines = label->height() / qMax(1, label->fontMetrics().height());
        QVERIFY2(lines >= 3, qPrintable(QString("expected several lines, got %1 (%2px tall, %3px per line)")
                                        .arg(lines).arg(label->height())
                                        .arg(label->fontMetrics().height())));

        // And the point of wrapping: the dialog fits without a horizontal bar.
        QCOMPARE(dlg->minimumSizeHint().width() <= 520, true);
        delete dlg;
    }

    /// An option with an unbreakable run (a path) must not set the dialog's
    /// minimum width to the width of that run.
    void anUnbreakableRunDoesNotSetTheMinimumWidth() {
        QDialog* dlg = buildDialog({kPathOption});
        QVERIFY2(dlg->minimumSizeHint().width() < 400,
                 qPrintable(QString("minimum width is %1 -- the path is driving it")
                            .arg(dlg->minimumSizeHint().width())));
        delete dlg;
    }

    /// Clicking the visible text selects the option. The text is a child label,
    /// so this is the case a naive fix gets wrong: the row is clickable, and the
    /// label alone is not.
    void clickingTheTextSelectsTheOption() {
        QDialog* dlg = buildDialog({kLongOption, kPathOption});
        dlg->resize(520, 400);
        dlg->show();
        QVERIFY(QTest::qWaitForWindowExposed(dlg));

        const QList<QRadioButton*> radios = options(dlg);
        QCOMPARE(radios.size(), 2);
        QVERIFY2(!radios.at(1)->isChecked(), "nothing is checked until it is clicked");

        QLabel* second = optionLabels(dlg).at(1);
        QTest::mouseClick(second, Qt::LeftButton, Qt::NoModifier, second->rect().center());
        QVERIFY2(radios.at(1)->isChecked(), "clicking the option's text selected it");
        QVERIFY2(!radios.at(0)->isChecked(), "and deselected the other one");

        // The indicator itself still works, and a click on the far edge of the
        // row -- past the end of the text -- does too.
        radios.at(0)->setChecked(true);
        QTest::mouseClick(second, Qt::LeftButton, Qt::NoModifier, QPoint(second->width() - 2, 2));
        QVERIFY2(radios.at(1)->isChecked(), "a click in the row's empty tail selects it too");
        delete dlg;
    }

    /// The answer is read back from the button's text, so the button keeps it.
    /// Drawing the label instead must not clear the button's own text.
    void theButtonKeepsItsTextForTheAnswer() {
        auto* rb = new WrappingRadio(kLongOption);
        QCOMPARE(rb->text(), kLongOption);
        QCOMPARE(rb->textLabel()->text(), kLongOption);

        // MainWindow sends the label half back as the answer, so the split has
        // to agree with the text the dialog built.
        QCOMPARE(rb->answerText(), QString("Wipe the target and rebuild it"));
        QCOMPARE(optionText(QStringLiteral("Keep"), QStringLiteral("the data partition")),
                 QString::fromUtf8("Keep  —  the data partition"));
        delete rb;
    }

    /// The hint the caller lays out with is the wrapped one. A plain radio
    /// button's hint is the width of the whole unwrapped sentence.
    void theSizeHintIsTheWrappedOne() {
        auto* rb = new WrappingRadio(kLongOption);
        QRadioButton plain(kLongOption);
        QVERIFY2(rb->sizeHint().width() < plain.sizeHint().width(),
                 qPrintable(QString("wrapping radio %1 vs plain %2")
                            .arg(rb->sizeHint().width()).arg(plain.sizeHint().width())));
        delete rb;
    }

    /// A stylesheet that makes the indicator bigger must not leave the text
    /// under it -- the margin comes from the style, not from a constant.
    void aLargerIndicatorPushesTheTextClear() {
        auto* dlg = buildDialog({kLongOption});
        dlg->setStyleSheet("QRadioButton::indicator { width:40px; height:40px; }");
        dlg->resize(520, 400);
        dlg->show();
        QVERIFY(QTest::qWaitForWindowExposed(dlg));

        auto* rb = dynamic_cast<WrappingRadio*>(options(dlg).first());
        QVERIFY(rb);
        const int indicator = rb->style()->pixelMetric(QStyle::PM_ExclusiveIndicatorWidth);
        const int gap = rb->style()->pixelMetric(QStyle::PM_RadioButtonLabelSpacing);
        QVERIFY2(rb->textLabel()->x() >= indicator + gap,
                 qPrintable(QString("label starts at %1, indicator+gap is %2")
                            .arg(rb->textLabel()->x()).arg(indicator + gap)));
        delete dlg;
    }

    /// The free-text "Other" choice matches the web UI: typing selects its
    /// radio, and submit reads the trimmed field text instead of the label.
    void otherChoiceIsAFreeTextOption() {
        QuestionOtherChoice other;
        QVERIFY2(!other.radio()->isChecked(), "Other starts unchecked by default");
        QCOMPARE(other.radio()->text(), QString("Other"));
        QVERIFY(!other.input()->placeholderText().isEmpty());

        other.input()->setText("  custom answer  ");
        QVERIFY2(other.radio()->isChecked(), "typing in the field selects Other");
        QCOMPARE(other.answerText(), QString("custom answer"));

        // Without model options the question defaults to Other, exactly as the
        // web modal checks its Other radio when options is empty.
        QuestionOtherChoice noOptions(true);
        QVERIFY2(noOptions.radio()->isChecked(), "Other is checked when there are no options");

        // Inside a QButtonGroup it is mutually exclusive with the model options.
        auto* dlg = new QDialog;
        auto* group = new QGroupBox("Pick");
        auto* gl = new QVBoxLayout(group);
        auto* first = new WrappingRadio("First");
        auto* choice = new QuestionOtherChoice;
        auto* bg = new QButtonGroup(dlg);
        bg->addButton(first, 0);
        bg->addButton(choice->radio(), 1);
        first->setChecked(true);
        gl->addWidget(first);
        gl->addWidget(choice);
        auto* outer = new QVBoxLayout(dlg);
        outer->addWidget(group);
        dlg->show();
        QVERIFY(QTest::qWaitForWindowExposed(dlg));
        QVERIFY(bg->checkedButton() == first);
        choice->input()->setText("typed");
        QVERIFY2(bg->checkedButton() == choice->radio(),
                 "typing selects Other inside the question's button group");
        delete dlg;
    }
};

QTEST_MAIN(TestQuestionOptionWrap)
#include "test_question_option_wrap.moc"
