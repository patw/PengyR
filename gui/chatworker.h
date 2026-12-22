#pragma once
#include <QObject>
#include <QThread>
#include <QMutex>
#include <QWaitCondition>
#include <QJsonObject>
#include <QJsonArray>
#include <atomic>
#include "pengy_ffi.h"

/// Mirrors Python's ChatWorker — runs the LLM chat in a background QThread.
/// Uses the Rust library's pengy_llm_chat_run() with a spin-wait for
/// tool confirmations (same pattern as Python's threading.Event).
class ChatWorker : public QObject {
    Q_OBJECT
public:
    explicit ChatWorker(QObject* parent = nullptr);
    ~ChatWorker();

    void start(const QString& baseUrl, const QString& apiKey,
               const QString& model, const QJsonArray& messages,
               const QString& toolConfirmation, const QString& reasoningEffort,
               bool preserveReasoning, bool stream);

    void setRecoveryChatId(const QString& id) { QByteArray bytes = id.toUtf8(); pengy_run_set_recovery(m_run, bytes.constData()); }
    void cancel();
    void sendConfirmation(bool confirmed, bool yoloTurn);

    bool isSudoPending() const { return m_sudoState.status == 1; }
    /// Host the pending sudo prompt is for; empty for the local machine.
    QString sudoHost() const { return QString::fromUtf8(m_sudoState.host); }
    void sendSudoPassword(const QString& password);
    void cancelSudo();

    bool isQuestionPending() const { return m_questionState.status == 1; }
    QByteArray questionJson() const {
        return QByteArray(m_questionState.questions_json,
                          qstrnlen(m_questionState.questions_json,
                                   sizeof(m_questionState.questions_json)));
    }
    void sendQuestionAnswers(const QStringList& answers);
    void cancelQuestion();

signals:
    void eventReceived(const QString& eventJson);
    void finished();
    void errorOccurred(const QString& message);

private:
    void run();

    // Shared state with Qt main thread for tool confirmation
    ConfirmState m_confirmState;
    SudoState m_sudoState;
    QuestionState m_questionState;
    QMutex m_mutex;
    QWaitCondition m_cond;
    std::atomic<bool> m_cancelled = false;

    // Parameters
    QString m_baseUrl, m_apiKey, m_model, m_messagesJson, m_toolConfirmation, m_reasoningEffort;
    bool m_preserveReasoning = false;
    bool m_stream = false;

    // Per-run tool context handle (Rust Arc<ToolContext>).
    PengyRun* m_run = nullptr;
};
