// Bench runner for libnunchuk: syncs one watch-only wallet against an Electrum
// server and prints its state as JSON lines, following the runner contract of
// the orchestrator.

#include <nunchuk.h>

#include <algorithm>
#include <chrono>
#include <condition_variable>
#include <cstdio>
#include <deque>
#include <filesystem>
#include <iostream>
#include <limits>
#include <memory>
#include <mutex>
#include <optional>
#include <stdexcept>
#include <string>
#include <thread>
#include <vector>

using nunchuk::Amount;
using nunchuk::AppSettings;
using nunchuk::BackendType;
using nunchuk::Chain;
using nunchuk::CoinStatus;
using nunchuk::ConnectionStatus;
using nunchuk::Nunchuk;
using nunchuk::TransactionStatus;
using nunchuk::UnspentOutput;
using nunchuk::Utils;
using nunchuk::Wallet;
using Clock = std::chrono::steady_clock;

namespace {

const char* const WALLET_NAME = "bench";
const char* const USAGE =
    "bench-nunchuk - sync a libnunchuk wallet and report its state\n"
    "\n"
    "USAGE:\n"
    "    bench-nunchuk --descriptor <d> --server <host:port> --datadir <dir> "
    "[OPTIONS]\n"
    "\n"
    "OPTIONS:\n"
    "    --expect-balance <sat>   wait for this confirmed balance before "
    "reporting\n"
    "    --watch <secs>           keep reporting every state change for this "
    "long\n";
// GetTransactionHistory pages, one page holds every tx of any profile.
const int HISTORY_PAGE = 1000000;
const auto BACKOFF_START = std::chrono::milliseconds(1);
const auto BACKOFF_MAX = std::chrono::milliseconds(32);

struct Args {
  std::string descriptor;
  std::string server;
  std::string datadir;
  std::optional<Amount> expect_balance;
  std::optional<std::chrono::seconds> watch;
};

Args ParseArgs(int argc, char** argv) {
  Args args;
  for (int i = 1; i < argc; i++) {
    std::string arg = argv[i];
    if (i + 1 >= argc) throw std::invalid_argument(arg + " requires a value");
    std::string value = argv[++i];
    if (arg == "--descriptor") {
      args.descriptor = value;
    } else if (arg == "--server") {
      args.server = "tcp://" + value;
    } else if (arg == "--datadir") {
      args.datadir = value;
    } else if (arg == "--expect-balance") {
      args.expect_balance = std::stoll(value);
    } else if (arg == "--watch") {
      args.watch = std::chrono::seconds(std::stoll(value));
    } else {
      throw std::invalid_argument("unknown argument: " + arg);
    }
  }
  if (args.descriptor.empty())
    throw std::invalid_argument("--descriptor is required");
  if (args.server.empty()) throw std::invalid_argument("--server is required");
  if (args.datadir.empty()) throw std::invalid_argument("--datadir is required");
  return args;
}

enum class Event { Online, TxUpdate, StdinClosed, WatchOver };

// Events from the libnunchuk threads and ours, handled on the main thread.
class Events {
 public:
  void Push(Event event) {
    {
      std::lock_guard<std::mutex> lock(mutex_);
      queue_.push_back(event);
    }
    cv_.notify_one();
  }

  Event Pop() {
    std::unique_lock<std::mutex> lock(mutex_);
    cv_.wait(lock, [&] { return !queue_.empty(); });
    Event event = queue_.front();
    queue_.pop_front();
    return event;
  }

 private:
  std::mutex mutex_;
  std::condition_variable cv_;
  std::deque<Event> queue_;
};

struct State {
  Amount balance;
  size_t tx_count;
  bool operator==(const State&) const = default;
};

State ReadState(Nunchuk& nu, const std::string& wallet_id) {
  std::vector<UnspentOutput> coins = nu.GetCoins(wallet_id);
  Amount balance = 0;
  for (const UnspentOutput& coin : coins) {
    if (coin.get_status() == CoinStatus::CONFIRMED) balance += coin.get_amount();
  }
  return {balance, nu.GetTransactionHistory(wallet_id, HISTORY_PAGE, 0).size()};
}

void Print(const State& state, Clock::time_point start) {
  auto elapsed = std::chrono::duration_cast<std::chrono::milliseconds>(
      Clock::now() - start);
  std::printf("{\"balance\":%lld,\"tx_count\":%zu,\"elapsed_ms\":%lld}\n",
              static_cast<long long>(state.balance), state.tx_count,
              static_cast<long long>(elapsed.count()));
  std::fflush(stdout);
}

std::unique_ptr<Nunchuk> Open(const Args& args) {
  // NunchukStorage creates the datadirs of every chain but regtest.
  std::filesystem::path regtest = std::filesystem::path(args.datadir) / "regtest";
  std::filesystem::create_directories(regtest / "wallets");
  std::filesystem::create_directories(regtest / "signers");
  AppSettings settings;
  settings.set_chain(Chain::REGTEST);
  settings.set_backend_type(BackendType::ELECTRUM);
  settings.set_electrum_servers({args.server});
  settings.set_storage_path(args.datadir);
  settings.enable_proxy(false);
  return nunchuk::MakeNunchuk(settings, "");
}

// The address scan CreateWallet starts in the background reports no end, but
// storing the first unused receive address is its last step.
void WaitScanned(Nunchuk& nu, const std::string& wallet_id) {
  auto delay = BACKOFF_START;
  while (nu.GetAddresses(wallet_id, false, false).empty()) {
    std::this_thread::sleep_for(delay);
    delay = std::min(delay * 2, BACKOFF_MAX);
  }
}

void Run(const Args& args) {
  Clock::time_point start = Clock::now();
  Utils::SetChain(Chain::REGTEST);
  Wallet wallet = Utils::ParseWalletDescriptor(args.descriptor);
  const std::string wallet_id = wallet.get_id();

  // Shared with the threads below, some may outlive this function.
  auto events = std::make_shared<Events>();
  std::unique_ptr<Nunchuk> nu = Open(args);
  bool fresh = !nu->HasWallet(wallet_id);
  nu->AddTransactionListener(
      [events](std::string, TransactionStatus, std::string) {
        events->Push(Event::TxUpdate);
      });
  // Starts the sync, see nix/nunchuk.patch.
  nu->AddBlockchainConnectionListener(
      [events](ConnectionStatus status, int, bool liquid) {
        if (!liquid && status == ConnectionStatus::ONLINE)
          events->Push(Event::Online);
      });
  std::thread([events] {
    std::cin.ignore(std::numeric_limits<std::streamsize>::max());
    events->Push(Event::StdinClosed);
  }).detach();

  // ONLINE comes once every known address is subscribed and refreshed.
  for (Event event = events->Pop(); event != Event::Online;
       event = events->Pop()) {
    if (event == Event::StdinClosed) return;
  }
  if (fresh) {
    wallet.set_name(WALLET_NAME);
    nu->CreateWallet(wallet, true);
    WaitScanned(*nu, wallet_id);
  }

  std::optional<State> reported;
  for (;;) {
    State state = ReadState(*nu, wallet_id);
    bool report = reported ? args.watch && *reported != state
                           : !args.expect_balance ||
                                 *args.expect_balance == state.balance;
    if (report) {
      if (!reported && args.watch) {
        std::thread([events, watch = *args.watch] {
          std::this_thread::sleep_for(watch);
          events->Push(Event::WatchOver);
        }).detach();
      }
      reported = state;
      Print(state, start);
    }
    Event event = events->Pop();
    if (event == Event::StdinClosed || event == Event::WatchOver) return;
  }
}

}  // namespace

int main(int argc, char** argv) {
  if (std::any_of(argv + 1, argv + argc, [](const std::string& arg) {
        return arg == "-h" || arg == "--help";
      })) {
    std::cout << USAGE;
    return 0;
  }
  try {
    Run(ParseArgs(argc, argv));
  } catch (const std::exception& e) {
    std::cerr << "bench-nunchuk: " << e.what() << "\n";
    return 1;
  }
  return 0;
}
